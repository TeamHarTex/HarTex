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

use std::str::FromStr;

use protocol::buffers::gateway::command::RequestGuildMembers;
use shared_types::id::{GuildId, UserId};
use twilight_model::gateway::{
    OpCode,
    payload::outgoing::{
        RequestGuildMembers as TwilightRequestGuildMembers,
        request_guild_members::{RequestGuildMemberId, RequestGuildMembersInfo},
    },
};

use crate::error::{GatewayError, GatewayResult};

pub fn request_guild_members(
    request: RequestGuildMembers,
) -> GatewayResult<TwilightRequestGuildMembers> {
    let length = request.user_ids.len();
    let user_ids = match length {
        0 => None,
        1 => Some(RequestGuildMemberId::One(UserId::from_str(
            &request.user_ids[0],
        )?)),
        2.. => Some(RequestGuildMemberId::Multiple(
            request
                .user_ids
                .into_iter()
                .map(|id| UserId::from_str(&id).map_err(GatewayError::from))
                .collect::<GatewayResult<Vec<UserId>>>()?,
        )),
    };

    Ok(TwilightRequestGuildMembers {
        op: OpCode::RequestGuildMembers,
        d: RequestGuildMembersInfo {
            guild_id: GuildId::from_str(&request.guild_id)?,
            limit: request.limit,
            nonce: request.nonce,
            presences: request.presences,
            query: request.query,
            user_ids,
        },
    })
}

#[cfg(test)]
mod tests {
    use protocol::buffers::gateway::command::RequestGuildMembers;
    use twilight_model::gateway::payload::outgoing::request_guild_members::RequestGuildMemberId;

    use super::request_guild_members;
    use crate::error::GatewayError;

    const GUILD_ID: &str = "123456789012345678";

    fn request(user_ids: &[&str]) -> RequestGuildMembers {
        RequestGuildMembers {
            guild_id: GUILD_ID.to_owned(),
            limit: Some(100),
            nonce: Some("nonce".to_owned()),
            presences: Some(true),
            query: Some(String::new()),
            user_ids: user_ids.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn no_user_ids() {
        let converted = request_guild_members(request(&[])).unwrap();

        assert!(converted.d.user_ids.is_none());
    }

    #[test]
    fn one_user_id() {
        let converted = request_guild_members(request(&["111111111111111111"])).unwrap();

        assert!(matches!(
            converted.d.user_ids,
            Some(RequestGuildMemberId::One(_))
        ));
    }

    #[test]
    fn multiple_user_ids() {
        let converted =
            request_guild_members(request(&["111111111111111111", "222222222222222222"])).unwrap();

        match converted.d.user_ids {
            Some(RequestGuildMemberId::Multiple(ids)) => assert_eq!(ids.len(), 2),
            other => panic!("expected multiple user ids, got {other:?}"),
        }
    }

    #[test]
    fn passes_through_fields() {
        let converted = request_guild_members(request(&[])).unwrap();

        assert_eq!(converted.d.guild_id.get(), GUILD_ID.parse::<u64>().unwrap());
        assert_eq!(converted.d.limit, Some(100));
        assert_eq!(converted.d.nonce.as_deref(), Some("nonce"));
        assert_eq!(converted.d.presences, Some(true));
        assert_eq!(converted.d.query.as_deref(), Some(""));
    }

    #[test]
    fn invalid_user_id() {
        let error = request_guild_members(request(&["not-an-id"])).unwrap_err();

        assert!(matches!(error, GatewayError::ParseInt(_)));
    }

    #[test]
    fn invalid_guild_id() {
        let mut request = request(&[]);
        request.guild_id = "not-an-id".to_owned();

        let error = request_guild_members(request).unwrap_err();

        assert!(matches!(error, GatewayError::ParseInt(_)));
    }
}
