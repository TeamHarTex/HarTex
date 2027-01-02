/*
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This file is part of HarTex.
 *
 * HarTex
 * Copyright (c) 2021-2027 HarTex Project Developers
 *
 * HarTex is free software; you can redistribute it and/or modify
 * it under the terms of the GNU Affero General Public License as published by
 * the Free Software Foundation; either version 3 of the License, or
 * (at your option) any later version.
 *
 * HarTex is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
 * GNU Affero General Public License for more details.
 *
 * You should have received a copy of the GNU Affero General Public License along
 * with HarTex. If not, see <https://www.gnu.org/licenses/>.
 */

use std::{
    pin::Pin,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use async_nats::jetstream::Context as JetstreamContext;
use futures_util::future::BoxFuture;
use opentelemetry::KeyValue;
use tokio::{sync::watch, time};
use twilight_gateway::{EventTypeFlags, Shard, StreamExt, error::ReceiveMessageError};
use twilight_model::gateway::{CloseCode, CloseFrame, event::Event};

pub use crate::shard::{
    handle::ShardHandle, supervisor::ShardSupervisor, termination::ShardLifecycleEvent,
};
use crate::{
    error::GatewayError,
    metrics::{GatewayMetrics, shard_attr},
    nats::events::publish_event,
};

const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

mod handle;
mod supervisor;
mod termination;

pub struct ShardFuture {
    fut: BoxFuture<'static, ShardLifecycleEvent>,
}

impl ShardFuture {
    pub fn new(
        shard: Shard,
        jetstream: JetstreamContext,
        rx: watch::Receiver<bool>,
        metrics: GatewayMetrics,
    ) -> Self {
        Self {
            fut: Box::pin(run(shard, jetstream, rx, metrics)),
        }
    }
}

impl Future for ShardFuture {
    type Output = ShardLifecycleEvent;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        self.get_mut().fut.as_mut().poll(ctx)
    }
}

enum ShardControlFlow {
    Continue,
    Publish,
    Terminate(ShardLifecycleEvent),
}

fn classify_event(event: &Event, shard: &Shard) -> ShardControlFlow {
    match event {
        Event::GatewayClose(close) => {
            let Some(frame) = close else {
                return ShardControlFlow::Terminate(reconnect_event(shard));
            };

            ShardControlFlow::Terminate(match CloseCode::try_from(frame.code) {
                Ok(CloseCode::InvalidSequence | CloseCode::SessionTimedOut) => {
                    ShardLifecycleEvent::reidentify(shard.id())
                }
                Ok(code) if code.can_reconnect() => reconnect_event(shard),
                Ok(code) => ShardLifecycleEvent::fatal(
                    shard.id(),
                    GatewayError::FatalCloseCode(code as u16),
                ),
                Err(_) => reconnect_event(shard),
            })
        }
        Event::GatewayInvalidateSession(resumable) => ShardControlFlow::Terminate(if *resumable {
            reconnect_event(shard)
        } else {
            ShardLifecycleEvent::reidentify(shard.id())
        }),
        Event::GatewayReconnect => ShardControlFlow::Terminate(reconnect_event(shard)),
        Event::GatewayHeartbeat | Event::GatewayHeartbeatAck | Event::GatewayHello(_) => {
            // this is a do nothing branch so these don't reach the
            // publish_event call, where we call unwrap() on the name method from
            // EventType.
            ShardControlFlow::Continue
        }
        _ => ShardControlFlow::Publish,
    }
}

async fn handle_event(
    shard: &mut Shard,
    jetstream: &JetstreamContext,
    metrics: &GatewayMetrics,
    result: Option<Result<Event, ReceiveMessageError>>,
) -> Option<ShardLifecycleEvent> {
    let Some(result) = result else {
        return Some(reconnect_event(shard));
    };

    let event = match result {
        Ok(event) => event,
        Err(err) => {
            let error = GatewayError::from(err);
            return if !error.shard_recoverable() {
                Some(ShardLifecycleEvent::fatal(shard.id(), error))
            } else {
                None
            };
        }
    };

    if matches!(&event, Event::GatewayHeartbeatAck)
        && let Some(latency) = shard.latency().recent().last()
    {
        metrics
            .heartbeat_latency
            .record(latency.as_secs_f64(), &[shard_attr(shard.id())]);
    }

    match classify_event(&event, shard) {
        ShardControlFlow::Continue => None,
        ShardControlFlow::Terminate(lifecycle) => Some(lifecycle),
        ShardControlFlow::Publish => {
            let event_type = event.kind().name().unwrap_or("UNKNOWN");
            let attributes = [
                shard_attr(shard.id()),
                KeyValue::new("event_type", event_type),
            ];
            metrics.events.add(1, &attributes);

            // being able to receive dispatch events implies a session is valid
            // so calling .unwrap() does not panic here
            let sequence = shard.session().unwrap().sequence();
            let started = Instant::now();
            let result = publish_event(jetstream, &event, shard.id(), sequence).await;
            metrics
                .publish_duration
                .record(started.elapsed().as_secs_f64(), &attributes);

            if let Err(error) = result {
                metrics.publish_errors.add(1, &[shard_attr(shard.id())]);
                tracing::error!(
                    shard = shard.id().number(),
                    error = %error,
                    "failed to publish gateway event"
                );
                return Some(ShardLifecycleEvent::fatal(shard.id(), error));
            }

            None
        }
    }
}

async fn run(
    mut shard: Shard,
    jetstream: JetstreamContext,
    mut shutdown: watch::Receiver<bool>,
    metrics: GatewayMetrics,
) -> ShardLifecycleEvent {
    loop {
        if *shutdown.borrow() {
            return shutdown_shard(&mut shard).await;
        }

        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return shutdown_shard(&mut shard).await;
                }
            }
            result = shard.next_event(EventTypeFlags::READY | EventTypeFlags::RESUMED) => {
                if let Some(termination) =
                    handle_event(&mut shard, &jetstream, &metrics, result).await
                {
                    return termination;
                }
            }
        }
    }
}

async fn shutdown_shard(shard: &mut Shard) -> ShardLifecycleEvent {
    shard.close(CloseFrame::NORMAL);
    let _ = time::timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
        while shard.next_event(EventTypeFlags::empty()).await.is_some() {}
    })
    .await;

    ShardLifecycleEvent::shutdown(shard.id())
}

fn reconnect_event(shard: &Shard) -> ShardLifecycleEvent {
    ShardLifecycleEvent::reconnect(
        shard.id(),
        shard.session().cloned(),
        shard.resume_url().map(ToOwned::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use twilight_gateway::{Config, ConfigBuilder, Intents, Session, Shard, ShardId};
    use twilight_model::gateway::{CloseFrame, event::Event, payload::incoming::Hello};

    use super::{ShardControlFlow, classify_event};
    use crate::{
        error::GatewayError,
        shard::{ShardLifecycleEvent, termination::TerminationReason},
    };

    fn shard() -> Shard {
        Shard::with_config(
            ShardId::ONE,
            Config::new("test-token".to_owned(), Intents::empty()),
        )
    }

    fn resumable_shard() -> Shard {
        let config = ConfigBuilder::from(Config::new("test-token".to_owned(), Intents::empty()))
            .session(Session::new(12, "session".to_owned()))
            .resume_url("wss://resume".to_owned())
            .build();

        Shard::with_config(ShardId::ONE, config)
    }

    fn close(code: u16) -> Event {
        Event::GatewayClose(Some(CloseFrame {
            code,
            reason: Cow::Borrowed(""),
        }))
    }

    fn termination(flow: ShardControlFlow) -> ShardLifecycleEvent {
        match flow {
            ShardControlFlow::Terminate(event) => event,
            ShardControlFlow::Continue => panic!("expected termination, got continue"),
            ShardControlFlow::Publish => panic!("expected termination, got publish"),
        }
    }

    fn reason(event: ShardLifecycleEvent) -> TerminationReason {
        match event {
            ShardLifecycleEvent::Terminated { reason, .. } => reason,
            ShardLifecycleEvent::RestartDue { .. } => panic!("expected terminated event"),
        }
    }

    #[tokio::test]
    async fn reconnectable_close_reconnects() {
        assert!(matches!(
            reason(termination(classify_event(&close(4000), &shard()))),
            TerminationReason::Reconnect { .. }
        ));
    }

    #[tokio::test]
    async fn invalid_sequence_reidentifies() {
        assert!(matches!(
            reason(termination(classify_event(&close(4007), &shard()))),
            TerminationReason::Reidentify
        ));
    }

    #[tokio::test]
    async fn session_timeout_reidentifies() {
        assert!(matches!(
            reason(termination(classify_event(&close(4009), &shard()))),
            TerminationReason::Reidentify
        ));
    }

    #[tokio::test]
    async fn unknown_close_code_reconnects() {
        assert!(matches!(
            reason(termination(classify_event(&close(1000), &shard()))),
            TerminationReason::Reconnect { .. }
        ));
    }

    #[tokio::test]
    async fn auth_failure_is_fatal() {
        assert!(matches!(
            reason(termination(classify_event(&close(4004), &shard()))),
            TerminationReason::Fatal(GatewayError::FatalCloseCode(4004))
        ));
    }

    #[tokio::test]
    async fn disallowed_intents_is_fatal() {
        assert!(matches!(
            reason(termination(classify_event(&close(4014), &shard()))),
            TerminationReason::Fatal(GatewayError::FatalCloseCode(4014))
        ));
    }

    #[tokio::test]
    async fn invalid_session_resumable_reconnects() {
        assert!(matches!(
            reason(termination(classify_event(
                &Event::GatewayInvalidateSession(true),
                &shard()
            ))),
            TerminationReason::Reconnect { .. }
        ));
    }

    #[tokio::test]
    async fn invalid_session_not_resumable_reidentifies() {
        assert!(matches!(
            reason(termination(classify_event(
                &Event::GatewayInvalidateSession(false),
                &shard()
            ))),
            TerminationReason::Reidentify
        ));
    }

    #[tokio::test]
    async fn reconnect_carries_session_and_url() {
        match reason(termination(classify_event(
            &Event::GatewayReconnect,
            &resumable_shard(),
        ))) {
            TerminationReason::Reconnect {
                session: Some(session),
                url: Some(url),
            } => {
                assert_eq!(session.id(), "session");
                assert_eq!(session.sequence(), 12);
                assert_eq!(url, "wss://resume");
            }
            _ => panic!("expected reconnect with session and url"),
        }
    }

    #[tokio::test]
    async fn resumed_is_published() {
        assert!(matches!(
            classify_event(&Event::Resumed, &shard()),
            ShardControlFlow::Publish
        ));
    }

    #[tokio::test]
    async fn heartbeat_continues() {
        assert!(matches!(
            classify_event(&Event::GatewayHeartbeat, &shard()),
            ShardControlFlow::Continue
        ));
    }

    #[tokio::test]
    async fn hello_continues() {
        assert!(matches!(
            classify_event(
                &Event::GatewayHello(Hello {
                    heartbeat_interval: 1
                }),
                &shard()
            ),
            ShardControlFlow::Continue
        ));
    }
}
