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

use async_nats::jetstream::Context;
use tokio::{
    sync::watch::Receiver,
    task::{Id, JoinError, JoinSet},
};
use twilight_gateway::{Command, Config, ConfigBuilder, Session, Shard};
use twilight_model::gateway::ShardId;

use crate::{
    error::{GatewayError, GatewayResult},
    shard::{ShardFuture, ShardHandle, ShardTermination, termination::TerminationReason},
};

enum ShardState {
    Running { handle: ShardHandle, task: Id },
    Stopped,
}

pub struct ShardSupervisor {
    id: ShardId,
    config: Config,
    state: ShardState,
    shutdown: Receiver<bool>,
}

impl ShardSupervisor {
    pub fn new(id: ShardId, config: Config, rx: Receiver<bool>) -> Self {
        Self {
            id,
            config,
            state: ShardState::Stopped,
            shutdown: rx,
        }
    }

    pub fn handle_join_error(&mut self, error: JoinError, _: &mut JoinSet<ShardTermination>) {
        self.state = ShardState::Stopped;

        if error.is_cancelled() {
            tracing::debug!(shard = self.id.number(), "shard task canceled");
            return;
        }

        tracing::error!(shard = self.id.number(), %error, "shard task panicked");
    }

    pub fn handle_termination(
        &mut self,
        termination: ShardTermination,
        tasks: &mut JoinSet<ShardTermination>,
        jetstream: Context,
    ) {
        match termination.reason {
            TerminationReason::Disconnected => {
                self.state = ShardState::Stopped;
                tracing::info!("shard {} disconnected", self.id.number());
            }
            TerminationReason::Error(error) => {
                self.state = ShardState::Stopped;
                tracing::error!("shard {} encountered an error: {}", self.id.number(), error);
            }
            TerminationReason::Reconnect => {
                self.state = ShardState::Stopped;
                tracing::info!("shard {} instructed to reconnect", self.id.number());
                self.spawn(tasks, jetstream);
            }
            TerminationReason::Resume { session, url } => {
                tracing::info!("shard {} instructed to resume", self.id.number());

                let Some(session) = session else {
                    tracing::error!(
                        "cannot resume shard {}, reconnecting instead",
                        self.id.number()
                    );

                    self.spawn(tasks, jetstream);
                    return;
                };

                self.spawn_resuming(tasks, session, url, jetstream);
            }
            TerminationReason::Shutdown => {
                self.state = ShardState::Stopped;
                tracing::info!("shard {} instructed to shut down", self.id.number());
            }
        }
    }

    pub fn send(&self, command: impl Command) -> GatewayResult<()> {
        match &self.state {
            ShardState::Running { handle, .. } => handle.send(command),
            ShardState::Stopped => Err(GatewayError::ShardNotRunning(self.id.number())),
        }
    }

    pub fn spawn(&mut self, tasks: &mut JoinSet<ShardTermination>, jetstream: Context) {
        let shard = Shard::with_config(self.id, self.config.clone());
        let handle = ShardHandle::new(shard.sender());
        let abort = tasks.spawn(ShardFuture::new(shard, jetstream, self.shutdown.clone()));

        self.state = ShardState::Running {
            handle,
            task: abort.id(),
        };
    }

    pub fn task_id(&self) -> Option<Id> {
        match &self.state {
            ShardState::Running { task, .. } => Some(*task),
            ShardState::Stopped => None,
        }
    }

    fn spawn_resuming(
        &mut self,
        tasks: &mut JoinSet<ShardTermination>,
        session: Session,
        url: Option<String>,
        jetstream: Context,
    ) {
        let mut builder = ConfigBuilder::from(self.config.clone()).session(session);
        if let Some(url) = url {
            builder = builder.resume_url(url);
        }
        let config = builder.build();

        let shard = Shard::with_config(self.id, config);
        let handle = ShardHandle::new(shard.sender());
        let abort = tasks.spawn(ShardFuture::new(shard, jetstream, self.shutdown.clone()));
        self.state = ShardState::Running {
            handle,
            task: abort.id(),
        };
    }
}
