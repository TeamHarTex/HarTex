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
    borrow::Cow,
    env::VarError,
    fmt::{Debug, Formatter, Result as FmtResult},
};

use serde::Deserialize;
use shellexpand::LookupError;

#[derive(Eq, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct EnvVar<'a>(Cow<'a, str>);

impl EnvVar<'_> {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl<'a> TryFrom<String> for EnvVar<'a> {
    type Error = LookupError<VarError>;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        shellexpand::env(&raw).map(|expanded| Self(expanded.into_owned().into()))
    }
}

impl<'a> Debug for EnvVar<'a> {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str("EnvVar(<redacted>)")
    }
}

#[derive(Deserialize)]
pub struct Settings<'a> {
    pub nats_server: Cow<'a, str>,
    pub token: EnvVar<'a>,
}
