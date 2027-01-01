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

use std::{collections::HashMap, iter, time::Duration};

use async_nats::{jetstream, jetstream::Context};
use futures_util::StreamExt;
use opentelemetry::metrics::Meter;
use protocol::buffers::gateway::command::GatewayCommand;
use shared_signal::ShutdownSignal;
use tokio::{
    pin,
    sync::watch::{self, Sender},
    task::JoinSet,
    time::sleep,
};
use twilight_gateway::{ConfigBuilder, Intents, queue::InMemoryQueue};
use twilight_http::Client;

use crate::{
    error::{GatewayError, GatewayResult},
    metrics::GatewayMetrics,
    nats::{GatewayCommandStream, events},
    shard::ShardSupervisor,
};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

pub struct GatewayRunner {
    commands: GatewayCommandStream,
    jetstream: Context,
    metrics: GatewayMetrics,
    shards: HashMap<u32, ShardSupervisor>,
    shutdown: Sender<bool>,
}

impl GatewayRunner {
    pub async fn new(token: String, nats_server: String, meter: Meter) -> GatewayResult<Self> {
        let client = Client::new(token.clone());
        let connect_info = client.gateway().authed().await?.model().await?;

        let nats_client = async_nats::connect(nats_server).await?;
        let jetstream = jetstream::new(nats_client.clone());
        let commands = GatewayCommandStream::new(nats_client).await?;

        let (tx, rx) = watch::channel(false);

        events::ensure_stream(&jetstream).await?;

        let queue = InMemoryQueue::new(
            connect_info.session_start_limit.max_concurrency,
            connect_info.session_start_limit.remaining,
            Duration::from_millis(connect_info.session_start_limit.reset_after),
            connect_info.session_start_limit.total,
        );

        let metrics = GatewayMetrics::new(&meter);

        // todo: add intents as we go
        let shard_config = ConfigBuilder::new(token, Intents::GUILDS)
            .queue(queue)
            .build();
        let shards = twilight_gateway::bucket(
            0,
            connect_info.session_start_limit.max_concurrency,
            connect_info.shards,
        )
        .zip(iter::repeat_n(shard_config, connect_info.shards as usize))
        .map(|(id, config)| {
            (
                id.number(),
                ShardSupervisor::new(id, config, rx.clone(), metrics.clone()),
            )
        })
        .collect();

        Ok(GatewayRunner {
            commands,
            jetstream,
            metrics,
            shards,
            shutdown: tx,
        })
    }

    pub async fn run(mut self) -> GatewayResult<()> {
        let Self { mut commands, .. } = self;

        let mut signals = ShutdownSignal::new()?;
        let mut tasks = JoinSet::new();
        for shard in self.shards.values_mut() {
            shard.spawn(&mut tasks, self.jetstream.clone());
        }

        loop {
            tokio::select! {
                Some(result) = commands.next() => match result {
                    Ok(command) => dispatch_command(&mut self.shards, command)
                        .unwrap_or_else(
                            |err| tracing::warn!(%err, "failed to dispatch gateway command")
                        ),
                    Err(err) => {
                        tracing::warn!(%err, "failed to receive shard command");
                        continue;
                    },
                },
                option = tasks.join_next() => {
                    let Some(result) = option else {
                        tracing::info!("all shard tasks have completed, gateway runner stopping");
                        break;
                    };

                    match result {
                        Ok(event) => {
                            let id = event.id();
                            let Some(supervisor) = self.shards.get_mut(&id.number()) else {
                                tracing::error!(shard = id.number(), "lifecycle event for unknown shard");
                                continue;
                            };

                            if let Err(error) = supervisor.handle_termination(
                                event,
                                &mut tasks,
                                self.jetstream.clone(),
                            ) {
                                tracing::error!(shard = id.number(), %error, "fatal shard error");
                                return Err(error);
                            }
                        },
                        Err(error) => {
                            let task = error.id();
                            if let Some(supervisor) = self
                                .shards
                                .values_mut()
                                .find(|supervisor| supervisor.task_id() == Some(task))
                            {
                                supervisor.handle_join_error(error, &mut tasks);
                            } else {
                                tracing::error!(%error, "shard task failed with no supervisor");
                            }
                        }
                    }
                }
                Some(()) = signals.next() => {
                    tracing::info!("shutdown signal received");
                    let _ = self.shutdown.send(true);

                    for shard in self.shards.values_mut() {
                        shard.begin_shutdown();
                    }

                    let abort = {
                        let drain = async {
                            while let Some(result) = tasks.join_next().await {
                                if let Err(error) = result {
                                    tracing::debug!(%error, "shard task ended while shutting down");
                                }
                            }
                        };
                        pin!(drain);

                        let deadline = sleep(SHUTDOWN_TIMEOUT);
                        pin!(deadline);

                        tokio::select! {
                            _ = &mut drain => false,
                            _ = &mut deadline => {
                                tracing::warn!("shutdown timed out");
                                true
                            }
                            Some(()) = signals.next() => {
                                tracing::warn!("second signal received, aborting");
                                true
                            }
                        }
                    };

                    if abort {
                        tasks.shutdown().await;
                    }

                    break;
                }
            }
        }

        Ok(())
    }
}

fn dispatch_command(
    shards: &mut HashMap<u32, ShardSupervisor>,
    gateway_command: GatewayCommand,
) -> GatewayResult<()> {
    let Some(supervisor) = shards.get_mut(&gateway_command.shard_id) else {
        return Err(GatewayError::UnknownShard(gateway_command.shard_id));
    };

    let Some(command) = gateway_command.command else {
        return Err(GatewayError::MissingCommand);
    };

    supervisor.send(command)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use protocol::buffers::gateway::command::{
        Command as GatewayCommandBody, GatewayCommand, RequestGuildMembers,
    };
    use tokio::sync::watch;
    use twilight_gateway::{Config, Intents, ShardId};

    use super::dispatch_command;
    use crate::{error::GatewayError, metrics::GatewayMetrics, shard::ShardSupervisor};

    fn supervisor() -> ShardSupervisor {
        let (_tx, rx) = watch::channel(false);
        let config = Config::new("test-token".to_owned(), Intents::empty());
        let metrics = GatewayMetrics::new(&opentelemetry::global::meter("hartex.gateway.tests"));

        ShardSupervisor::new(ShardId::ONE, config, rx, metrics)
    }

    fn command() -> GatewayCommand {
        GatewayCommand {
            shard_id: 0,
            command: Some(GatewayCommandBody::RequestGuildMembers(
                RequestGuildMembers {
                    guild_id: "123456789012345678".to_owned(),
                    limit: None,
                    nonce: None,
                    presences: None,
                    query: None,
                    user_ids: Vec::new(),
                },
            )),
        }
    }

    #[tokio::test]
    async fn dispatch_to_stopped_shard() {
        let mut shards = HashMap::from([(0, supervisor())]);

        let error = dispatch_command(&mut shards, command()).unwrap_err();

        assert!(
            matches!(error, GatewayError::ShardNotRunning(0)),
            "unexpected error: {error:?}"
        );
    }

    #[tokio::test]
    async fn dispatch_to_unknown_shard() {
        let mut shards = HashMap::from([(0, supervisor())]);
        let mut command = command();
        command.shard_id = 1;

        let error = dispatch_command(&mut shards, command).unwrap_err();

        assert!(matches!(error, GatewayError::UnknownShard(1)));
    }

    #[tokio::test]
    async fn dispatch_without_command() {
        let mut shards = HashMap::from([(0, supervisor())]);
        let command = GatewayCommand {
            shard_id: 0,
            command: None,
        };

        let error = dispatch_command(&mut shards, command).unwrap_err();

        assert!(matches!(error, GatewayError::MissingCommand));
    }
}
