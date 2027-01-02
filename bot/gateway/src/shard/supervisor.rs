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
    collections::VecDeque,
    time::{Duration, Instant},
};

use async_nats::jetstream::Context;
use opentelemetry::KeyValue;
use protocol::buffers::gateway::command::Command;
use tokio::{
    sync::watch,
    task::{AbortHandle, Id, JoinError, JoinSet},
    time,
};
use twilight_gateway::{Config, ConfigBuilder, Session, Shard};
use twilight_model::gateway::ShardId;

use crate::{
    error::{GatewayError, GatewayResult},
    metrics::{GatewayMetrics, shard_attr},
    nats::conversion,
    shard::{ShardFuture, ShardHandle, ShardLifecycleEvent, termination::TerminationReason},
};

const RESTART_BASE: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(60);
const HEALTHY_THRESHOLD: Duration = Duration::from_secs(300);

enum ShardAction {
    Resume {
        session: Session,
        url: Option<String>,
    },
    Identify,
}

enum ShardTransition {
    Respawn,
    Restart(ResumeState),
    Stop,
    Fatal(GatewayError),
    Ignore,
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

#[derive(Default)]
struct ResumeState {
    session: Option<Session>,
    url: Option<String>,
}

pub struct ShardSupervisor {
    id: ShardId,
    config: Config,
    metrics: GatewayMetrics,
    pending_commands: VecDeque<Command>,
    state: ShardState,
    shutdown: watch::Receiver<bool>,
    resume: ResumeState,
    restart_attempt: u32,
}

impl ShardSupervisor {
    pub fn new(
        id: ShardId,
        config: Config,
        shutdown: watch::Receiver<bool>,
        metrics: GatewayMetrics,
    ) -> Self {
        Self {
            id,
            config,
            metrics,
            pending_commands: VecDeque::new(),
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
        self.metrics
            .restarts
            .add(1, &[shard_attr(self.id), KeyValue::new("reason", "panic")]);
        self.schedule_restart(tasks);
    }

    pub fn handle_termination(
        &mut self,
        event: ShardLifecycleEvent,
        tasks: &mut JoinSet<ShardLifecycleEvent>,
        jetstream: Context,
    ) -> GatewayResult<()> {
        let restart_reason = match &event {
            ShardLifecycleEvent::Terminated {
                reason: TerminationReason::Reconnect { .. },
                ..
            } => "reconnect",
            ShardLifecycleEvent::Terminated {
                reason: TerminationReason::Reidentify,
                ..
            } => "reidentify",
            _ => "unknown",
        };

        match self.transition(event) {
            ShardTransition::Respawn => self.spawn_next(tasks, jetstream),
            ShardTransition::Restart(resume) => {
                self.resume = resume;
                self.metrics.restarts.add(
                    1,
                    &[shard_attr(self.id), KeyValue::new("reason", restart_reason)],
                );
                self.schedule_restart(tasks);
            }
            ShardTransition::Stop => self.state = ShardState::Stopped,
            ShardTransition::Fatal(error) => {
                self.metrics.fatal_errors.add(1, &[shard_attr(self.id)]);
                self.state = ShardState::Stopped;
                return Err(error);
            }
            ShardTransition::Ignore => {}
        }

        Ok(())
    }

    fn transition(&self, event: ShardLifecycleEvent) -> ShardTransition {
        if *self.shutdown.borrow() {
            return ShardTransition::Stop;
        }

        match event {
            ShardLifecycleEvent::RestartDue { .. } => {
                if matches!(self.state, ShardState::Restarting { .. }) {
                    ShardTransition::Respawn
                } else {
                    ShardTransition::Ignore
                }
            }
            ShardLifecycleEvent::Terminated { id, reason } => {
                debug_assert_eq!(id, self.id);

                match reason {
                    TerminationReason::Reconnect { session, url } => {
                        ShardTransition::Restart(ResumeState { session, url })
                    }
                    TerminationReason::Reidentify => {
                        ShardTransition::Restart(ResumeState::default())
                    }
                    TerminationReason::Fatal(error) => ShardTransition::Fatal(error),
                    TerminationReason::Shutdown => ShardTransition::Stop,
                }
            }
        }
    }

    pub fn begin_shutdown(&mut self) {
        if let ShardState::Restarting { task } = &self.state {
            task.abort();
            self.state = ShardState::Stopped;
        }

        let buffered = self.pending_commands.len() as i64;
        if buffered > 0 {
            self.metrics
                .buffered_commands
                .add(-buffered, &[shard_attr(self.id)]);
        }
        self.pending_commands.clear();
        self.resume = ResumeState::default();
    }

    pub fn task_id(&self) -> Option<Id> {
        match &self.state {
            ShardState::Running { task, .. } => Some(*task),
            ShardState::Restarting { .. } | ShardState::Stopped => None,
        }
    }

    pub fn send(&mut self, command: Command) -> GatewayResult<()> {
        match &self.state {
            ShardState::Running { handle, .. } => {
                let cmd = match command {
                    Command::RequestGuildMembers(request) => {
                        conversion::request_guild_members(request)?
                    }
                };
                handle.send(cmd)
            }
            ShardState::Restarting { .. } => {
                self.pending_commands.push_back(command);
                self.metrics
                    .buffered_commands
                    .add(1, &[shard_attr(self.id)]);
                Ok(())
            }
            ShardState::Stopped => Err(GatewayError::ShardNotRunning(self.id.number())),
        }
    }

    pub fn spawn(&mut self, tasks: &mut JoinSet<ShardLifecycleEvent>, jetstream: Context) {
        self.metrics.spawns.add(
            1,
            &[shard_attr(self.id), KeyValue::new("action", "identify")],
        );
        let shard = Shard::with_config(self.id, self.config.clone());
        self.spawn_shard(shard, tasks, jetstream);
    }

    fn flush_pending(&mut self) {
        let ShardState::Running { handle, .. } = &self.state else {
            return;
        };

        while let Some(command) = self.pending_commands.pop_front() {
            self.metrics
                .buffered_commands
                .add(-1, &[shard_attr(self.id)]);
            let command = match command {
                Command::RequestGuildMembers(request) => conversion::request_guild_members(request),
            };

            match command {
                Ok(command) => {
                    if let Err(error) = handle.send(command) {
                        tracing::warn!(shard = self.id.number(), %error, "failed to send buffered command");
                        break;
                    }
                }
                Err(error) => {
                    tracing::warn!(shard = self.id.number(), %error, "dropping invalid buffered command");
                }
            }
        }
    }

    fn spawn_next(&mut self, tasks: &mut JoinSet<ShardLifecycleEvent>, jetstream: Context) {
        match next_action(&self.resume) {
            ShardAction::Resume { session, url } => {
                self.resume = ResumeState::default();
                self.spawn_resuming(tasks, session, url, jetstream);
            }
            ShardAction::Identify => {
                self.resume = ResumeState::default();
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

        self.metrics
            .spawns
            .add(1, &[shard_attr(self.id), KeyValue::new("action", "resume")]);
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
        let abort = tasks.spawn(ShardFuture::new(
            shard,
            jetstream,
            self.shutdown.clone(),
            self.metrics.clone(),
        ));

        self.state = ShardState::Running {
            handle,
            task: abort.id(),
            started_at: Instant::now(),
        };
        self.flush_pending();
    }

    fn schedule_restart(&mut self, tasks: &mut JoinSet<ShardLifecycleEvent>) {
        if matches!(&self.state, ShardState::Running { started_at, .. }
            if started_at.elapsed() >= HEALTHY_THRESHOLD)
        {
            self.restart_attempt = 0;
        }

        self.restart_attempt = self.restart_attempt.saturating_add(1);
        let delay = restart_delay(self.restart_attempt);
        self.metrics
            .backoff
            .record(delay.as_secs_f64(), &[shard_attr(self.id)]);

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

fn next_action(resume: &ResumeState) -> ShardAction {
    match &resume.session {
        Some(session) => ShardAction::Resume {
            session: session.clone(),
            url: resume.url.clone(),
        },
        None => ShardAction::Identify,
    }
}

fn restart_delay(attempt: u32) -> Duration {
    (RESTART_BASE * 2u32.pow(attempt.saturating_sub(1).min(6))).min(RESTART_MAX)
}

#[cfg(test)]
mod tests {
    use std::{
        future::pending,
        time::{Duration, Instant},
    };

    use protocol::buffers::gateway::command::{Command as GatewayCommand, RequestGuildMembers};
    use tokio::{sync::watch, task::JoinSet, time::advance};
    use twilight_gateway::{Config, Intents, Session, Shard, ShardId};

    use super::{
        HEALTHY_THRESHOLD, RESTART_MAX, ResumeState, ShardAction, ShardHandle, ShardLifecycleEvent,
        ShardState, ShardSupervisor, ShardTransition, next_action, restart_delay,
    };
    use crate::{error::GatewayError, metrics::GatewayMetrics};

    fn supervisor() -> (ShardSupervisor, watch::Sender<bool>) {
        let (tx, rx) = watch::channel(false);
        let config = Config::new("test-token".to_owned(), Intents::empty());
        let metrics = GatewayMetrics::new(&opentelemetry::global::meter("hartex.gateway.tests"));

        (ShardSupervisor::new(ShardId::ONE, config, rx, metrics), tx)
    }

    #[tokio::test]
    async fn backoff_grows_and_caps() {
        assert_eq!(restart_delay(1), Duration::from_secs(1));
        assert_eq!(restart_delay(2), Duration::from_secs(2));
        assert_eq!(restart_delay(3), Duration::from_secs(4));
        assert_eq!(restart_delay(7), RESTART_MAX);
        assert_eq!(restart_delay(100), RESTART_MAX);
    }

    #[tokio::test]
    async fn resumes_when_session_available() {
        let resume = ResumeState {
            session: Some(Session::new(1, "session".to_owned())),
            url: Some("wss://resume".to_owned()),
        };

        assert!(matches!(next_action(&resume), ShardAction::Resume { .. }));
    }

    #[tokio::test]
    async fn identifies_without_session() {
        assert!(matches!(
            next_action(&ResumeState::default()),
            ShardAction::Identify
        ));
    }

    #[tokio::test]
    async fn shutdown_stops() {
        let (supervisor, _tx) = supervisor();

        assert!(matches!(
            supervisor.transition(ShardLifecycleEvent::shutdown(ShardId::ONE)),
            ShardTransition::Stop
        ));
    }

    #[tokio::test]
    async fn reconnect_restarts_with_resume_state() {
        let (supervisor, _tx) = supervisor();

        match supervisor.transition(ShardLifecycleEvent::reconnect(
            ShardId::ONE,
            Some(Session::new(5, "session".to_owned())),
            Some("wss://resume".to_owned()),
        )) {
            ShardTransition::Restart(resume) => {
                assert!(resume.session.is_some());
                assert!(resume.url.is_some());
            }
            _ => panic!("expected restart"),
        }
    }

    #[tokio::test]
    async fn reidentify_restarts_without_resume_state() {
        let (supervisor, _tx) = supervisor();

        match supervisor.transition(ShardLifecycleEvent::reidentify(ShardId::ONE)) {
            ShardTransition::Restart(resume) => {
                assert!(resume.session.is_none());
                assert!(resume.url.is_none());
            }
            _ => panic!("expected restart"),
        }
    }

    #[tokio::test]
    async fn fatal_is_fatal() {
        let (supervisor, _tx) = supervisor();

        assert!(matches!(
            supervisor.transition(ShardLifecycleEvent::fatal(
                ShardId::ONE,
                GatewayError::FatalCloseCode(4004)
            )),
            ShardTransition::Fatal(_)
        ));
    }

    #[tokio::test]
    async fn restart_due_without_restarting_is_ignored() {
        let (supervisor, _tx) = supervisor();

        assert!(matches!(
            supervisor.transition(ShardLifecycleEvent::restart_due(ShardId::ONE)),
            ShardTransition::Ignore
        ));
    }

    #[tokio::test]
    async fn shutdown_flag_stops_reconnect() {
        let (supervisor, tx) = supervisor();
        tx.send(true).unwrap();

        assert!(matches!(
            supervisor.transition(ShardLifecycleEvent::reconnect(ShardId::ONE, None, None)),
            ShardTransition::Stop
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn restart_timer_completes() {
        let (mut supervisor, _tx) = supervisor();
        let mut tasks = JoinSet::new();

        supervisor.schedule_restart(&mut tasks);
        assert!(matches!(supervisor.state, ShardState::Restarting { .. }));
        assert_eq!(supervisor.restart_attempt, 1);

        advance(Duration::from_secs(1)).await;

        let event = tasks.join_next().await.unwrap().unwrap();
        assert!(matches!(event, ShardLifecycleEvent::RestartDue { .. }));
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_aborts_restart_timer() {
        let (mut supervisor, _tx) = supervisor();
        let mut tasks = JoinSet::new();

        supervisor.schedule_restart(&mut tasks);
        supervisor.begin_shutdown();

        assert!(matches!(supervisor.state, ShardState::Stopped));

        let result = tasks.join_next().await.unwrap();
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("expected the restart timer to be canceled"),
        };
        assert!(error.is_cancelled());
    }

    #[tokio::test(start_paused = true)]
    async fn healthy_uptime_resets_attempts() {
        let (mut supervisor, _) = supervisor();
        let mut tasks = JoinSet::new();

        let shard = Shard::with_config(
            ShardId::ONE,
            Config::new("test-token".to_owned(), Intents::empty()),
        );
        let handle = ShardHandle::new(shard.sender());
        let pending_task = tasks.spawn(pending::<ShardLifecycleEvent>());
        let task = pending_task.id();
        pending_task.abort();

        supervisor.state = ShardState::Running {
            handle,
            task,
            started_at: Instant::now() - HEALTHY_THRESHOLD - Duration::from_secs(1),
        };
        supervisor.restart_attempt = 5;

        supervisor.schedule_restart(&mut tasks);

        assert_eq!(supervisor.restart_attempt, 1);
    }

    fn command() -> GatewayCommand {
        GatewayCommand::RequestGuildMembers(RequestGuildMembers {
            guild_id: "123456789012345678".to_owned(),
            limit: None,
            nonce: None,
            presences: None,
            query: None,
            user_ids: Vec::new(),
        })
    }

    /// Builds a `Running` state. The returned `Shard` must stay alive so the
    /// command channel isn't closed.
    fn running_state(tasks: &mut JoinSet<ShardLifecycleEvent>) -> (ShardState, Shard) {
        let shard = Shard::with_config(
            ShardId::ONE,
            Config::new("test-token".to_owned(), Intents::empty()),
        );
        let handle = ShardHandle::new(shard.sender());

        let pending_task = tasks.spawn(pending::<ShardLifecycleEvent>());
        let task = pending_task.id();
        pending_task.abort();

        (
            ShardState::Running {
                handle,
                task,
                started_at: Instant::now(),
            },
            shard,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn buffers_commands_while_restarting() {
        let (mut supervisor, _tx) = supervisor();
        let mut tasks = JoinSet::new();

        supervisor.schedule_restart(&mut tasks);
        supervisor.send(command()).unwrap();

        assert!(matches!(supervisor.state, ShardState::Restarting { .. }));
        assert_eq!(supervisor.pending_commands.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn flush_pending_drains_buffer() {
        let (mut supervisor, _tx) = supervisor();
        let mut tasks = JoinSet::new();

        supervisor.schedule_restart(&mut tasks);
        supervisor.send(command()).unwrap();

        let (state, _shard) = running_state(&mut tasks);
        supervisor.state = state;

        supervisor.flush_pending();

        assert!(supervisor.pending_commands.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn running_shard_does_not_buffer() {
        let (mut supervisor, _tx) = supervisor();
        let mut tasks = JoinSet::new();

        let (state, _shard) = running_state(&mut tasks);
        supervisor.state = state;

        supervisor.send(command()).unwrap();

        assert!(supervisor.pending_commands.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_clears_buffer() {
        let (mut supervisor, _tx) = supervisor();
        let mut tasks = JoinSet::new();

        supervisor.schedule_restart(&mut tasks);
        supervisor.send(command()).unwrap();

        supervisor.begin_shutdown();

        assert!(supervisor.pending_commands.is_empty());
    }

    #[tokio::test]
    async fn send_to_stopped_shard_errors() {
        let (mut supervisor, _tx) = supervisor();

        let error = supervisor.send(command()).unwrap_err();

        assert!(matches!(error, GatewayError::ShardNotRunning(0)));
    }
}
