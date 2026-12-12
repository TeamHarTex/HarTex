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

pub mod command {
    pub use super::generated::{GatewayCommand, RequestGuildMembers, gateway_command::Command};
}

pub mod event {
    pub use super::generated::{GatewayEvent, Ready, Resumed, gateway_event::Body};
}

mod generated {
    include!(concat!(env!("OUT_DIR"), "/gateway.command.rs"));
    include!(concat!(env!("OUT_DIR"), "/gateway.event.rs"));
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::event::{Body, GatewayEvent, Ready, Resumed};

    fn ready() -> Ready {
        Ready {
            gateway_version: 10,
            application_id: "1".to_owned(),
            user_id: "2".to_owned(),
            session_id: "session".to_owned(),
            resume_gateway_url: "wss://resume".to_owned(),
            guild_ids: vec!["3".to_owned(), "4".to_owned()],
        }
    }

    #[test]
    fn body_from_ready() {
        assert_eq!(Body::from(ready()), Body::Ready(ready()));
    }

    #[test]
    fn gateway_event_roundtrip() {
        let event = GatewayEvent {
            shard_id: 7,
            sequence: 42,
            body: Some(Body::Ready(ready())),
        };

        let encoded = event.encode_to_vec();
        let decoded = GatewayEvent::decode(encoded.as_slice()).unwrap();

        assert_eq!(decoded, event);
    }

    #[test]
    fn gateway_event_default() {
        let event = GatewayEvent::default();

        assert_eq!(event.shard_id, 0);
        assert_eq!(event.sequence, 0);
        assert!(event.body.is_none());
    }

    #[test]
    fn body_from_resumed() {
        assert_eq!(Body::from(Resumed {}), Body::Resumed(Resumed {}));
    }

    #[test]
    fn resumed_event_roundtrip() {
        let event = GatewayEvent {
            shard_id: 1,
            sequence: 2,
            body: Some(Body::Resumed(Resumed {})),
        };

        let encoded = event.encode_to_vec();
        let decoded = GatewayEvent::decode(encoded.as_slice()).unwrap();

        assert_eq!(decoded, event);
    }
}
