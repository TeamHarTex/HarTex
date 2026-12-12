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
    io::Result as IoResult,
    pin::Pin,
    task::{Context, Poll},
};

use futures_util::Stream;
#[cfg(not(unix))]
use tokio::signal::ctrl_c;
#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};

pub struct ShutdownSignal {
    #[cfg(unix)]
    interrupt: Signal,
    #[cfg(unix)]
    terminate: Signal,
    #[cfg(not(unix))]
    ctrl_c: Pin<Box<dyn Future<Output = IoResult<()>> + Send>>,
}

impl ShutdownSignal {
    pub fn new() -> IoResult<Self> {
        Ok(Self {
            #[cfg(unix)]
            interrupt: signal(SignalKind::interrupt())?,
            #[cfg(unix)]
            terminate: signal(SignalKind::terminate())?,
            #[cfg(not(unix))]
            ctrl_c: Box::pin(ctrl_c()),
        })
    }
}

impl Stream for ShutdownSignal {
    type Item = ();

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        #[cfg(unix)]
        {
            if this.interrupt.poll_recv(cx).is_ready() {
                return Poll::Ready(Some(()));
            }
            if this.terminate.poll_recv(cx).is_ready() {
                return Poll::Ready(Some(()));
            }
        }

        #[cfg(not(unix))]
        if let Poll::Ready(result) = this.ctrl_c.as_mut().poll(cx) {
            if let Err(error) = result {
                tracing::error!(%error, "ctrl-c listener failed");
                return Poll::Ready(None);
            }

            // re-arm: the previous future is consumed after resolving
            this.ctrl_c = Box::pin(ctrl_c());
            return Poll::Ready(Some(()));
        }

        Poll::Pending
    }
}
