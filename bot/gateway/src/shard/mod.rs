/*
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This file is part of HarTex.
 *
 * HarTex
 * Copyright (c) 2021-2026 HarTex Project Developers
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
    time::Duration,
};

use async_nats::jetstream::Context as JetstreamContext;
use futures_util::future::BoxFuture;
use tokio::{sync::watch, time};
use twilight_gateway::{EventTypeFlags, Shard, StreamExt, error::ReceiveMessageError};
use twilight_model::gateway::{CloseCode, CloseFrame, event::Event};

pub use crate::shard::{
    handle::ShardHandle, supervisor::ShardSupervisor, termination::ShardLifecycleEvent,
};
use crate::{error::GatewayError, nats::events::publish_event};

const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

mod handle;
mod supervisor;
mod termination;

pub struct ShardFuture {
    fut: BoxFuture<'static, ShardLifecycleEvent>,
}

impl ShardFuture {
    pub fn new(shard: Shard, jetstream: JetstreamContext, rx: watch::Receiver<bool>) -> Self {
        Self {
            fut: Box::pin(run(shard, jetstream, rx)),
        }
    }
}

impl Future for ShardFuture {
    type Output = ShardLifecycleEvent;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        self.get_mut().fut.as_mut().poll(ctx)
    }
}

async fn handle_event(
    shard: &mut Shard,
    jetstream: &JetstreamContext,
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

    match event {
        Event::GatewayClose(close) => {
            let Some(frame) = close else {
                return Some(reconnect_event(shard));
            };

            return Some(match CloseCode::try_from(frame.code) {
                Ok(CloseCode::InvalidSequence | CloseCode::SessionTimedOut) => {
                    ShardLifecycleEvent::reidentify(shard.id())
                }
                Ok(code) if code.can_reconnect() => reconnect_event(shard),
                Ok(code) => ShardLifecycleEvent::fatal(
                    shard.id(),
                    GatewayError::FatalCloseCode(code as u16),
                ),
                Err(_) => reconnect_event(shard),
            });
        }
        Event::GatewayInvalidateSession(resumable) => {
            return Some(if resumable {
                reconnect_event(shard)
            } else {
                ShardLifecycleEvent::reidentify(shard.id())
            });
        }
        Event::GatewayReconnect => {
            return Some(reconnect_event(shard));
        }
        Event::GatewayHeartbeat | Event::GatewayHeartbeatAck | Event::GatewayHello(_) => {
            // this is a do nothing branch so these don't reach the
            // publish_event call, where we call unwrap() on the name method from
            // EventType.
        }
        event => {
            // being able to receive dispatch events implies a session is valid
            // so calling .unwrap() does not panic here
            let sequence = shard.session().unwrap().sequence();
            if let Err(error) = publish_event(&jetstream, &event, shard.id(), sequence).await {
                tracing::warn!(
                    shard = shard.id().number(),
                    error = %error,
                    "failed to publish gateway event"
                );
            }
        }
    }

    None
}

async fn run(
    mut shard: Shard,
    jetstream: JetstreamContext,
    mut shutdown: watch::Receiver<bool>,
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
            result = shard.next_event(EventTypeFlags::READY) => {
                if let Some(termination) = handle_event(&mut shard, &jetstream, result).await {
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
