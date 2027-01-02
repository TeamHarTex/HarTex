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
    num::ParseIntError,
    process::{ExitCode, Termination},
};

use async_nats::{
    ConnectError, SubscribeError,
    jetstream::context::{CreateStreamError, PublishError},
};
use config::ConfigError;
use prost::DecodeError;
use shared_telemetry::error::TelemetryError;
use thiserror::Error;
use tracing::subscriber::SetGlobalDefaultError;
use twilight_gateway::error::{ChannelError, ReceiveMessageError, ReceiveMessageErrorType};
use twilight_http::{Error as TwilightHttpError, response::DeserializeBodyError};

#[derive(Debug, Error)]
pub enum GatewayError {
    #[error("channel error: {0}")]
    Channel(#[from] ChannelError),
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("fatal gateway close code: {0}")]
    FatalCloseCode(u16),
    #[error("gateway message receive error: {0}")]
    GatewayMessage(#[from] ReceiveMessageError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("body deserialization error: {0}")]
    JsonDeserialization(#[from] DeserializeBodyError),
    #[error("gateway command has no command body")]
    MissingCommand,
    #[error("NATS connection error: {0}")]
    NatsConnection(#[from] ConnectError),
    #[error("NATS stream creation error: {0}")]
    NatsCreateStreamError(#[from] CreateStreamError),
    #[error("protobuf payload decode error: {0}")]
    NatsProtobufPayloadDecode(#[from] DecodeError),
    #[error("NATS publish error: {0}")]
    NatsPublishError(#[from] PublishError),
    #[error("NATS subscriber error: {0}")]
    NatsSubscriber(#[from] SubscribeError),
    #[error("parse int error: {0}")]
    ParseInt(#[from] ParseIntError),
    #[error("set global default error: {0}")]
    SetGlobalDefault(#[from] SetGlobalDefaultError),
    #[error("shard not running: {0}")]
    ShardNotRunning(u32),
    #[error("telemetry error: {0}")]
    Telemetry(#[from] TelemetryError),
    #[error("http error: {0}")]
    TwilightHttp(#[from] TwilightHttpError),
    #[error("unknown shard: {0}")]
    UnknownShard(u32),
}

impl GatewayError {
    pub fn shard_recoverable(&self) -> bool {
        match self {
            GatewayError::Channel(_)
            | GatewayError::NatsConnection(_)
            | GatewayError::NatsPublishError(_)
            | GatewayError::NatsSubscriber(_)
            | GatewayError::ShardNotRunning(_)
            | GatewayError::TwilightHttp(_)
            | GatewayError::UnknownShard(_) => true,
            GatewayError::Config(_)
            | GatewayError::FatalCloseCode(_)
            | GatewayError::Io(_)
            | GatewayError::JsonDeserialization(_)
            | GatewayError::MissingCommand
            | GatewayError::NatsProtobufPayloadDecode(_)
            | GatewayError::NatsCreateStreamError(_)
            | GatewayError::ParseInt(_)
            | GatewayError::SetGlobalDefault(_)
            | GatewayError::Telemetry(_) => false,
            GatewayError::GatewayMessage(err) => message_error_recoverable(err.kind()),
        }
    }
}

fn message_error_recoverable(kind: &ReceiveMessageErrorType) -> bool {
    !matches!(kind, ReceiveMessageErrorType::Reconnect)
}

pub type GatewayResult<T> = Result<T, GatewayError>;

pub struct GatewayTermination<T>(GatewayResult<T>);

impl<T> From<GatewayResult<T>> for GatewayTermination<T> {
    fn from(result: GatewayResult<T>) -> Self {
        GatewayTermination(result)
    }
}

impl<T: Termination> Termination for GatewayTermination<T> {
    fn report(self) -> ExitCode {
        match self.0 {
            Ok(value) => value.report(),
            Err(err) => {
                tracing::error!("{err}");
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::ParseIntError;

    use twilight_gateway::error::ReceiveMessageErrorType;

    use super::{GatewayError, message_error_recoverable};

    #[test]
    fn shard_not_running_is_recoverable() {
        assert!(GatewayError::ShardNotRunning(1).shard_recoverable());
    }

    #[test]
    fn fatal_close_code_is_not_recoverable() {
        assert!(!GatewayError::FatalCloseCode(4004).shard_recoverable());
    }

    #[test]
    fn parse_error_is_not_recoverable() {
        let error: ParseIntError = "x".parse::<u32>().unwrap_err();

        assert!(!GatewayError::ParseInt(error).shard_recoverable());
    }

    #[test]
    fn message_error_recoverability() {
        assert!(!message_error_recoverable(
            &ReceiveMessageErrorType::Reconnect
        ));
        assert!(message_error_recoverable(
            &ReceiveMessageErrorType::Deserializing {
                event: "{}".to_owned(),
            }
        ));
    }
}
