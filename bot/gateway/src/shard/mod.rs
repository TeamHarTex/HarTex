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
use tokio::{sync::watch::Receiver, time::timeout};
use twilight_gateway::{EventTypeFlags, Shard, StreamExt, error::ReceiveMessageError};
use twilight_model::gateway::{CloseCode, CloseFrame, event::Event};

pub use crate::shard::{
    handle::ShardHandle, supervisor::ShardSupervisor, termination::ShardTermination,
};
use crate::{error::GatewayError, nats::events::publish_event};

// todo: configure this
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

mod handle;
mod supervisor;
mod termination;

pub struct ShardFuture {
    fut: BoxFuture<'static, ShardTermination>,
}

impl ShardFuture {
    pub fn new(shard: Shard, jetstream: JetstreamContext, rx: Receiver<bool>) -> Self {
        Self {
            fut: Box::pin(run(shard, jetstream, rx)),
        }
    }
}

impl Future for ShardFuture {
    type Output = ShardTermination;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        self.get_mut().fut.as_mut().poll(ctx)
    }
}

async fn handle_event(
    shard: &mut Shard,
    jetstream: &JetstreamContext,
    result: Option<Result<Event, ReceiveMessageError>>,
) -> Option<ShardTermination> {
    let Some(result) = result else {
        return Some(ShardTermination::disconnected(shard.id()));
    };

    let event = match result {
        Ok(event) => event,
        Err(err) => {
            let error = GatewayError::from(err);
            return if !error.shard_recoverable() {
                Some(ShardTermination::error(shard.id(), error))
            } else {
                None
            };
        }
    };

    match event {
        Event::GatewayClose(close) => {
            let Some(frame) = close else {
                return Some(ShardTermination::disconnected(shard.id()));
            };
            let Ok(code) = CloseCode::try_from(frame.code) else {
                tracing::error!("unknown gateway close code: {}", frame.code);
                return Some(ShardTermination::disconnected(shard.id()));
            };

            return Some(if code.can_reconnect() {
                ShardTermination::reconnect(shard.id())
            } else {
                ShardTermination::disconnected(shard.id())
            });
        }
        Event::GatewayInvalidateSession(resumable) => {
            return Some(if resumable {
                let session = shard.session().cloned();
                let resume_url = shard.resume_url().map(ToOwned::to_owned);

                ShardTermination::resume(shard.id(), session, resume_url)
            } else {
                ShardTermination::reconnect(shard.id())
            });
        }
        Event::GatewayReconnect => {
            return Some(ShardTermination::reconnect(shard.id()));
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
    mut shutdown: Receiver<bool>,
) -> ShardTermination {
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

async fn shutdown_shard(shard: &mut Shard) -> ShardTermination {
    shard.close(CloseFrame::NORMAL);
    let _ = timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
        while shard.next_event(EventTypeFlags::empty()).await.is_some() {}
    })
    .await;

    ShardTermination::shutdown(shard.id())
}
