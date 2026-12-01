//! Login (docs/design/launcher.md, M8 docs/design/M8-persistence-accounts.md): an `Auth` trait
//! whose result is always a [`Session`] — the display name `play` spawns with and, for a real
//! account, the logged-in [`AccountSession`] the Play button turns into a connect token.
//!
//! - [`AccountAuth`]: username + password against the server's HTTPS endpoints (login or
//!   register). Blocking (TLS + argon2 on the server): the launcher runs it on a worker thread.
//! - [`DevAuth`]: any non-empty name, no password — local development, offline play and bots
//!   (the server's `--auth dev`, docs/design/M3-multiplayer.md).

use std::sync::Arc;

use crate::net::account::AccountSession;

/// The result of logging in.
#[derive(Clone, Debug)]
pub struct Session {
    pub display_name: String,
    /// `Some` for a real account (M8); `None` for dev / offline.
    pub account: Option<Arc<AccountSession>>,
}

pub trait Auth {
    fn login(&self) -> anyhow::Result<Session>;
}

/// Any non-empty display name, no real authentication.
pub struct DevAuth {
    pub display_name: String,
}

impl Auth for DevAuth {
    fn login(&self) -> anyhow::Result<Session> {
        let name = self.display_name.trim();
        anyhow::ensure!(!name.is_empty(), "enter a display name");
        Ok(Session { display_name: name.to_owned(), account: None })
    }
}

/// A server account (M8).
pub struct AccountAuth {
    /// The game server's address (`host[:port]`); its auth endpoints share it over TCP.
    pub server: String,
    pub username: String,
    pub password: String,
    /// Create the account first.
    pub register: bool,
}

impl Auth for AccountAuth {
    fn login(&self) -> anyhow::Result<Session> {
        anyhow::ensure!(!self.server.trim().is_empty(), "enter the server address");
        anyhow::ensure!(!self.username.trim().is_empty(), "enter your username");
        anyhow::ensure!(!self.password.is_empty(), "enter your password");
        // (The typed error is kept: the launcher recognises a certificate change and offers to re-trust.)
        let s = AccountSession::login(&self.server, &self.username, &self.password, self.register)?;
        Ok(Session { display_name: s.account(), account: Some(s) })
    }
}

impl Drop for AccountAuth {
    /// Best effort: don't leave the password lying around in freed memory longer than needed.
    fn drop(&mut self) {
        // SAFETY: overwriting a `String`'s initialised bytes with zeros keeps it valid UTF-8.
        unsafe { self.password.as_bytes_mut().fill(0) };
    }
}
