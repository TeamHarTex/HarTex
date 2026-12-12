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
use twilight_gateway::Session;
use twilight_model::gateway::ShardId;

use crate::error::GatewayError;

pub enum TerminationReason {
    Fatal(GatewayError),
    Reconnect {
        session: Option<Session>,
        url: Option<String>,
    },
    Reidentify,
    Shutdown,
}

pub enum ShardLifecycleEvent {
    Terminated {
        id: ShardId,
        reason: TerminationReason,
    },
    RestartDue {
        id: ShardId,
    },
}

impl ShardLifecycleEvent {
    fn terminated(id: ShardId, reason: TerminationReason) -> Self {
        Self::Terminated { id, reason }
    }

    pub fn id(&self) -> ShardId {
        match self {
            Self::Terminated { id, .. } | Self::RestartDue { id } => *id,
        }
    }

    pub fn reconnect(id: ShardId, session: Option<Session>, url: Option<String>) -> Self {
        Self::terminated(id, TerminationReason::Reconnect { session, url })
    }

    pub fn reidentify(id: ShardId) -> Self {
        Self::terminated(id, TerminationReason::Reidentify)
    }

    pub fn fatal(id: ShardId, error: GatewayError) -> Self {
        Self::terminated(id, TerminationReason::Fatal(error))
    }

    pub fn shutdown(id: ShardId) -> Self {
        Self::terminated(id, TerminationReason::Shutdown)
    }

    pub fn restart_due(id: ShardId) -> Self {
        Self::RestartDue { id }
    }
}
