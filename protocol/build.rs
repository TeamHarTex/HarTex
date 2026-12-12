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

use prost_build::Config;

pub fn main() {
    println!("cargo:rerun-if-changed=buffers");

    let mut config = Config::new();
    let mut to_compile = vec![];

    if cfg!(feature = "gateway") {
        config.type_attribute(
            "gateway.event.GatewayEvent.body",
            "#[derive(::derive_more::From)]",
        );

        to_compile.extend_from_slice(&[
            "buffers/gateway.command.proto",
            "buffers/gateway.event.proto",
        ]);
    }

    config.compile_protos(&to_compile, &["buffers"]).unwrap();
}
