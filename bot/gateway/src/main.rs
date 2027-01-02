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

use std::env;

use config::{Config, File};
use tracing::subscriber;

use crate::{
    boot::Settings,
    error::{GatewayResult, GatewayTermination},
    gateway::GatewayRunner,
};

mod boot;
mod error;
mod gateway;
mod metrics;
mod nats;
mod shard;

#[tokio::main]
async fn main() -> GatewayTermination<()> {
    main_impl().await.into()
}

async fn main_impl() -> GatewayResult<()> {
    subscriber::set_global_default(shared_tracing::subscriber())?;

    let mut telemetry = shared_telemetry::init("hartex-gateway")?;

    let settings_path =
        env::var("HARTEX_BOOT_SETTINGS").unwrap_or_else(|_| "boot.settings.yml".to_owned());

    tracing::trace!(path = %settings_path, "loading boot configuration...");
    let config = Config::builder()
        .add_source(File::with_name(&settings_path))
        .build()?;
    let settings = config.try_deserialize::<Settings>()?;

    let gateway = GatewayRunner::new(
        settings.token.expose().to_owned(),
        settings.nats_server.to_string(),
        telemetry.meter("hartex.gateway"),
    )
    .await?;

    let result = gateway.run().await;
    telemetry.shutdown();
    result
}
