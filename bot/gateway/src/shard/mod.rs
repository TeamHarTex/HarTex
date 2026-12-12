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
};

use async_nats::jetstream::Context as JetstreamContext;
use futures_util::future::BoxFuture;
use twilight_gateway::{EventTypeFlags, Shard, StreamExt};
use twilight_model::gateway::{CloseCode, event::Event};

pub use crate::shard::{
    handle::ShardHandle, supervisor::ShardSupervisor, termination::ShardTermination,
};
use crate::{error::GatewayError, nats::events::publish_event};

mod handle;
mod supervisor;
mod termination;

pub struct ShardFuture {
    fut: BoxFuture<'static, ShardTermination>,
}

impl ShardFuture {
    pub fn new(mut shard: Shard, jetstream: JetstreamContext) -> Self {
        let fut = Box::pin(async move {
            // todo: add more event type flags as we go
            while let Some(result) = shard.next_event(EventTypeFlags::READY).await {
                let event = match result {
                    Ok(event) => event,
                    Err(err) => {
                        let error = GatewayError::from(err);
                        if !error.shard_recoverable() {
                            return ShardTermination::error(shard.id(), error);
                        }

                        continue;
                    }
                };

                match event {
                    Event::GatewayClose(close) => {
                        let Some(frame) = close else {
                            return ShardTermination::disconnected(shard.id());
                        };
                        let Ok(code) = CloseCode::try_from(frame.code) else {
                            tracing::error!("unknown gateway close code: {}", frame.code);
                            return ShardTermination::disconnected(shard.id());
                        };

                        return if code.can_reconnect() {
                            ShardTermination::reconnect(shard.id())
                        } else {
                            ShardTermination::disconnected(shard.id())
                        };
                    }
                    Event::GatewayInvalidateSession(resumable) => {
                        return if resumable {
                            let session = shard.session().cloned();
                            let resume_url = shard.resume_url().map(ToOwned::to_owned);

                            ShardTermination::resume(shard.id(), session, resume_url)
                        } else {
                            ShardTermination::reconnect(shard.id())
                        };
                    }
                    Event::GatewayReconnect => {
                        return ShardTermination::reconnect(shard.id());
                    }
                    Event::GatewayHeartbeat
                    | Event::GatewayHeartbeatAck
                    | Event::GatewayHello(_) => {
                        // this is a do nothing branch so these don't reach the
                        // publish_event call, where we call unwrap() on the name method from
                        // EventType.
                    }
                    event => {
                        // being able to receive dispatch events implies a session is valid
                        // so calling .unwrap() does not panic here
                        let sequence = shard.session().unwrap().sequence();
                        if let Err(error) =
                            publish_event(&jetstream, &event, shard.id(), sequence).await
                        {
                            tracing::warn!(
                                shard = shard.id().number(),
                                error = %error,
                                "failed to publish gateway event"
                            );
                        }
                    }
                }
            }

            ShardTermination::disconnected(shard.id())
        });

        Self { fut }
    }
}

impl Future for ShardFuture {
    type Output = ShardTermination;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        self.get_mut().fut.as_mut().poll(ctx)
    }
}
