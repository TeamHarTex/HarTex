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

use std::time::{Duration, Instant};

use async_nats::jetstream::Context;
use tokio::{
    sync::watch,
    task::{AbortHandle, Id, JoinError, JoinSet},
    time,
};
use twilight_gateway::{Command, Config, ConfigBuilder, Session, Shard};
use twilight_model::gateway::ShardId;

use crate::{
    error::{GatewayError, GatewayResult},
    shard::{ShardFuture, ShardHandle, ShardLifecycleEvent, termination::TerminationReason},
};

const RESTART_BASE: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(60);
const HEALTHY_THRESHOLD: Duration = Duration::from_secs(300);

#[derive(Default)]
struct ResumeState {
    session: Option<Session>,
    url: Option<String>,
}

enum ShardState {
    Running {
        handle: ShardHandle,
        task: Id,
        started_at: Instant,
    },
    Restarting {
        task: AbortHandle,
    },
    Stopped,
}

pub struct ShardSupervisor {
    id: ShardId,
    config: Config,
    state: ShardState,
    shutdown: watch::Receiver<bool>,
    resume: ResumeState,
    restart_attempt: u32,
}

impl ShardSupervisor {
    pub fn new(id: ShardId, config: Config, shutdown: watch::Receiver<bool>) -> Self {
        Self {
            id,
            config,
            state: ShardState::Stopped,
            shutdown,
            resume: ResumeState::default(),
            restart_attempt: 0,
        }
    }

    pub fn handle_join_error(
        &mut self,
        error: JoinError,
        tasks: &mut JoinSet<ShardLifecycleEvent>,
    ) {
        if *self.shutdown.borrow() {
            self.state = ShardState::Stopped;
            return;
        }

        if error.is_cancelled() {
            tracing::debug!(shard = self.id.number(), "shard task canceled");
            self.state = ShardState::Stopped;
            return;
        }

        tracing::error!(shard = self.id.number(), %error, "shard task panicked");
        self.resume = ResumeState::default();
        self.schedule_restart(tasks);
    }

    pub fn handle_termination(
        &mut self,
        event: ShardLifecycleEvent,
        tasks: &mut JoinSet<ShardLifecycleEvent>,
        jetstream: Context,
    ) -> GatewayResult<()> {
        if *self.shutdown.borrow() {
            self.state = ShardState::Stopped;
            return Ok(());
        }

        match event {
            ShardLifecycleEvent::RestartDue { .. } => {
                if matches!(self.state, ShardState::Restarting { .. }) {
                    self.spawn_next(tasks, jetstream);
                }
            }
            ShardLifecycleEvent::Terminated { id, reason } => {
                debug_assert_eq!(id, self.id);

                match reason {
                    TerminationReason::Reconnect { session, url } => {
                        self.resume = ResumeState { session, url };
                        self.schedule_restart(tasks);
                    }
                    TerminationReason::Reidentify => {
                        self.resume = ResumeState::default();
                        self.schedule_restart(tasks);
                    }
                    TerminationReason::Fatal(error) => {
                        self.state = ShardState::Stopped;
                        return Err(error);
                    }
                    TerminationReason::Shutdown => {
                        self.state = ShardState::Stopped;
                    }
                }
            }
        }

        Ok(())
    }

    pub fn begin_shutdown(&mut self) {
        if let ShardState::Restarting { task } = &self.state {
            task.abort();
            self.state = ShardState::Stopped;
        }

        self.resume = ResumeState::default();
    }

    pub fn task_id(&self) -> Option<Id> {
        match &self.state {
            ShardState::Running { task, .. } => Some(*task),
            ShardState::Restarting { .. } | ShardState::Stopped => None,
        }
    }

    pub fn send(&self, command: impl Command) -> GatewayResult<()> {
        match &self.state {
            ShardState::Running { handle, .. } => handle.send(command),
            ShardState::Restarting { .. } | ShardState::Stopped => {
                Err(GatewayError::ShardNotRunning(self.id.number()))
            }
        }
    }

    pub fn spawn(&mut self, tasks: &mut JoinSet<ShardLifecycleEvent>, jetstream: Context) {
        let shard = Shard::with_config(self.id, self.config.clone());
        self.spawn_shard(shard, tasks, jetstream);
    }

    fn spawn_next(&mut self, tasks: &mut JoinSet<ShardLifecycleEvent>, jetstream: Context) {
        match self.resume.session.take() {
            Some(session) => {
                let url = self.resume.url.take();
                self.spawn_resuming(tasks, session, url, jetstream);
            }
            None => {
                self.resume.url = None;
                self.spawn(tasks, jetstream);
            }
        }
    }

    fn spawn_resuming(
        &mut self,
        tasks: &mut JoinSet<ShardLifecycleEvent>,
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
        self.spawn_shard(shard, tasks, jetstream);
    }

    fn spawn_shard(
        &mut self,
        shard: Shard,
        tasks: &mut JoinSet<ShardLifecycleEvent>,
        jetstream: Context,
    ) {
        let handle = ShardHandle::new(shard.sender());
        let abort = tasks.spawn(ShardFuture::new(shard, jetstream, self.shutdown.clone()));

        self.state = ShardState::Running {
            handle,
            task: abort.id(),
            started_at: Instant::now(),
        };
    }

    fn schedule_restart(&mut self, tasks: &mut JoinSet<ShardLifecycleEvent>) {
        if matches!(&self.state, ShardState::Running { started_at, .. }
            if started_at.elapsed() >= HEALTHY_THRESHOLD)
        {
            self.restart_attempt = 0;
        }

        self.restart_attempt = self.restart_attempt.saturating_add(1);
        let delay = (RESTART_BASE * 2u32.pow(self.restart_attempt.saturating_sub(1).min(6)))
            .min(RESTART_MAX);

        tracing::warn!(
            shard = self.id.number(),
            attempt = self.restart_attempt,
            delay_secs = delay.as_secs(),
            resume = self.resume.session.is_some(),
            "restarting shard"
        );

        let id = self.id;
        let task = tasks.spawn(async move {
            time::sleep(delay).await;
            ShardLifecycleEvent::restart_due(id)
        });

        self.state = ShardState::Restarting { task };
    }
}
