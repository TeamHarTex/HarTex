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
    borrow::Cow,
    env::{self, VarError},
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

    fn resolve_with<F>(raw: &str, lookup: F) -> Result<String, LookupError<VarError>>
    where
        F: FnMut(&str) -> Result<Option<String>, VarError>,
    {
        shellexpand::env_with_context(raw, lookup).map(|expanded| expanded.into_owned())
    }
}

impl<'a> TryFrom<String> for EnvVar<'a> {
    type Error = LookupError<VarError>;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::resolve_with(&raw, |name| env::var(name).map(Some))
            .map(|resolved| Self(resolved.into()))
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

#[cfg(test)]
mod tests {
    use std::env::VarError;

    use super::EnvVar;

    fn lookup(name: &str) -> Result<Option<String>, VarError> {
        match name {
            "SET" => Ok(Some("value".to_owned())),
            "EMPTY" => Ok(Some(String::new())),
            _ => Err(VarError::NotPresent),
        }
    }

    #[test]
    fn expands_variables() {
        assert_eq!(EnvVar::resolve_with("${SET}", lookup).unwrap(), "value");
    }

    #[test]
    fn expands_all_occurrences() {
        assert_eq!(
            EnvVar::resolve_with("$SET-${SET}", lookup).unwrap(),
            "value-value"
        );
    }

    #[test]
    fn uses_default_for_unset() {
        assert_eq!(
            EnvVar::resolve_with("${UNSET:-fallback}", lookup).unwrap(),
            "fallback"
        );
    }

    #[test]
    fn empty_variable_is_not_replaced_by_default() {
        assert_eq!(
            EnvVar::resolve_with("${EMPTY:-fallback}", lookup).unwrap(),
            ""
        );
    }

    #[test]
    fn missing_variable_is_an_error() {
        let error = EnvVar::resolve_with("${UNSET}", lookup).unwrap_err();

        assert_eq!(error.var_name, "UNSET");
        assert_eq!(error.cause, VarError::NotPresent);
    }

    #[test]
    fn escapes_dollar_sign() {
        assert_eq!(EnvVar::resolve_with("$$SET", lookup).unwrap(), "$SET");
    }

    #[test]
    fn leaves_plain_text_alone() {
        assert_eq!(
            EnvVar::resolve_with("plain text", lookup).unwrap(),
            "plain text"
        );
    }

    #[test]
    fn debug_redacts_value() {
        let variable: EnvVar<'_> = EnvVar("secret".into());

        assert_eq!(format!("{variable:?}"), "EnvVar(<redacted>)");
    }
}
