// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A data model and flow for Mastodon-style oauth login.
//!
//! This is entirely separate from the UI layers (except for choices around string types).
//!
//! This currently requires that the program was executed using `cargo run`, and stores all data in `placehero/user_data`.
//! We make these choices because:
//! - We're support storing sensitive data (i.e. tokens), and it's helpful if we always keep this
//!   consistently in a single place.
//! - We are an example, and so don't want to pollute the user's home directory, etc.
//!
//! If you're using this code to implement your own Mastodon (or similar) client implementation,
//! you should choose a data location relevant to your install method.

use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use xilem::masonry::core::ArcStr;

#[derive(Serialize, Deserialize)]
/// Versioned on-disk login data. Deserialize directly from JSON so that
/// integer application-generation map keys use `serde_json`'s key parser.
pub(super) struct LoginData {
    version: LoginVersion,
    /// Information about each server you've connected to.
    /// Key is the server's hostname, e.g. "mastodon.social".
    // TODO: Presumably we don't want to support non-https servers?
    // We want to display the servers in alphabetical order.
    servers: BTreeMap<ArcStr, MastodonServer>,
    accounts: Vec<RemoteAccount>,
}

impl LoginData {
    /// Read and validate saved login data, returning only display metadata.
    ///
    /// See the module level data for information about where the login data is stored.
    ///
    /// This function returns an error if the login file cannot be loaded or parsed.
    // TODO: Would it be worth loading this async? Probably not.
    pub(super) fn load_summary() -> anyhow::Result<ArcStr> {
        let file_path = login_file_path().ok_or_else(|| {
            anyhow::anyhow!("Run Placehero with cargo run from its example project")
        })?;
        Self::load_at(&file_path).map(|data| data.account_summary().into())
    }

    fn load_at(file_path: &Path) -> anyhow::Result<Self> {
        let data = match std::fs::read_to_string(file_path) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: LoginVersion::V0,
                    servers: BTreeMap::new(),
                    accounts: Vec::new(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        Self::parse(&data)
    }

    fn parse(data: &str) -> anyhow::Result<Self> {
        serde_json::from_str(data).map_err(|_| {
            anyhow::anyhow!("Stored login data has an invalid format; the file was not changed")
        })
    }

    // Only the non-secret display metadata is presented by the unfinished login UI.
    // Saved tokens are not copied into an active session until authentication is implemented.
    fn account_summary(&self) -> String {
        let mut lines = vec![format!(
            "Saved servers: {}, saved accounts: {}",
            self.servers.len(),
            self.accounts.len()
        )];
        lines.extend(
            self.servers
                .iter()
                .map(|(host, server)| format!("Server: {} ({host})", server.cached_name)),
        );
        lines.extend(self.accounts.iter().map(|account| {
            let mode = match account.kind {
                AccountKind::ReadOnly => "read-only",
                AccountKind::ReadWrite => "read/write",
            };
            format!(
                "Account: {} ({}, {mode})",
                account.cached_name, account.server_url
            )
        }));
        lines.join("\n")
    }
}

/// Get the path to the login data file.
///
/// That file might not actually exist yet.
/// This function returns `None` if we're not executed by using `cargo run`.
fn login_file_path() -> Option<PathBuf> {
    let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") else {
        // Note that we also give GUI guidance to the user.
        tracing::warn!("Placehero wasn't executed under `cargo run`.");
        return None;
    };
    let mut path = PathBuf::from(manifest_dir);
    if !path.ends_with("placehero") {
        tracing::debug!(
            manifest_path = ?path,
            "Placehero code might have been copied to different project."
        );
        return None;
    }
    path.push("user_data/login.json");
    Some(path)
}

#[derive(Serialize, Deserialize)]
struct RemoteApp {
    /// The client id of the OAuth app.
    client_id: String,
    /// The client secret of the OAuth app.
    client_secret: String,
    /// The "scopes" we created this application with.
    /// Used to determine whether we need to recreate the application, because our
    /// set of required scopes has changed.
    ///
    /// Ideally, we'd recover these dynamically, but that isn't currently feasible as the Mastodon API
    /// doesn't expose this, and also doesn't expose the right fields in `verify_credentials`.
    scopes: HashSet<String>,
    /// The redirection URIs we created this application with. Same caveat as `scopes`.
    redirect_uris: Vec<String>,
    /// The "name" we created this app with.
    ///
    /// Stored in case we ever change the name of the Placehero app, we want to recreate the application.
    /// N.B. we want to do this dynamically at each login; that is, we don't need to do this for accounts
    /// which are logged-in but dormant, at least not immediately. Same caveat as `scopes`.
    ///
    /// This is amongst the reasons that [`MastodonServer::apps`] has generations.
    app_name: String,
    /// The "website url" we created this app with. Same caveat as `scopes`.
    app_website: String,
    // These fields can be added backwards-compatibly using:
    // These would be used if we ever change the URL and/or name of the application.
    // (This should be opt-in because it requires the user to re-authenticate)
    // #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    // allow_outdated_name: bool,
    // #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    // allow_outdated_url: bool,
}
/// Information associated about a single server which the user has clients on.
///
/// This will be stored in the `user_data` folder.
#[derive(Serialize, Deserialize)]
struct MastodonServer {
    /// The name most recently associated with the server, to give immediate feedback on loading.
    cached_name: ArcStr,
    // TODO: Store a picture?
    /// The currently associated apps with this server.
    /// For new logins, the most recent app should be preferred, if it has the right
    /// app name, scopes and website.
    ///
    /// The key is the "generation" of app associated with this server.
    ///
    /// Note on privacy: Sharing application within each server is fine
    /// because Mastodon doesn't expose which `id` was used for an application.
    ///
    /// We're assuming that all Mastodon servers supported are trusted (and so it's not a
    /// privacy violation for them to know that two accounts are linked).
    ///
    /// `BTreeMap` because we regularly need to get the "last" value; in most
    /// cases we expect there to be fewer than 4 items.
    apps: BTreeMap<u64, RemoteApp>,
    /// The first unused generation.
    app_generation: u64,
    /// For login, whether the user has multiple accounts on this server
    /// (and therefore will want to ).
    multiple_accounts: bool,
}

#[derive(Serialize, Deserialize)]
enum AccountKind {
    ReadOnly,
    ReadWrite,
}

#[derive(Serialize, Deserialize)]
struct RemoteAccount {
    /// The username most recently associated with the account, to give immediate feedback on loading.
    cached_name: String,
    kind: AccountKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    persisted_token: Option<String>,
    server_url: String,
    server_app_generation: u64,
}

/// The data stored in the file `user_data/login.json`.
///
/// Only version 0 is currently supported. The login screen reads this format
/// without authenticating or rewriting the file.
///
/// Our login strategy is broadly as follows:
/// - Once per server (which you're logging in from), we create an app, will all of the potentially used scopes.
/// - If the previously created app doesn't have the right scopes, we make a new one (after revoking the login token to the old app).
/// - We then log the user in to this app, with the scopes they request.
///    - We by default check "auto-login" for read-only scopes
///    - We support auto-login for read-write scopes
///
/// The name "app" is a pretty poor one from Mastodon, because it instead more closely refers to
/// a "login session".
#[derive(Serialize, Deserialize)]
enum LoginVersion {
    #[serde(rename = "0")]
    V0,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_accounts_are_displayed_without_credentials() {
        let data = LoginData::parse(
            r#"{
            "version": "0",
            "servers": {
                "example.test": {
                    "cached_name": "Example",
                    "apps": {
                        "0": {
                            "client_id": "test-client",
                            "client_secret": "synthetic-secret",
                            "scopes": ["read"],
                            "redirect_uris": [],
                            "app_name": "Placehero",
                            "app_website": "https://example.test"
                        }
                    },
                    "app_generation": 1,
                    "multiple_accounts": false
                }
            },
            "accounts": [{
                "cached_name": "alice",
                "kind": "ReadOnly",
                "persisted_token": "synthetic-token",
                "server_url": "https://example.test",
                "server_app_generation": 0
            }]
        }"#,
        )
        .unwrap();
        let serialized = serde_json::to_string(&data).unwrap();
        let data = LoginData::parse(&serialized).unwrap();
        assert_eq!(
            data.account_summary(),
            "Saved servers: 1, saved accounts: 1\nServer: Example (example.test)\nAccount: alice (https://example.test, read-only)",
            "only public account and server metadata belongs in the login preview"
        );
    }

    #[test]
    fn invalid_or_empty_login_data_is_handled_without_a_session() {
        assert!(
            LoginData::parse(r#"{"version":"unsupported"}"#).is_err(),
            "unsupported formats must fail"
        );
        assert!(
            LoginData::parse("not json").is_err(),
            "malformed data must fail"
        );
        let empty = LoginData::parse(r#"{"version":"0","servers":{},"accounts":[]}"#).unwrap();
        assert_eq!(
            empty.account_summary(),
            "Saved servers: 0, saved accounts: 0",
            "an empty store has no remembered accounts"
        );
    }
}
