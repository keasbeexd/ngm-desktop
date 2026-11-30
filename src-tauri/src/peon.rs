//! Talking to NGM Peon (ngmpeon.app/api/app, see ngm-hub's src/app/api.ts).
//! HTTPS only, to one address, with this computer's key.

use serde::{Deserialize, Serialize};
use std::time::Duration;

const BASE: &str = "https://ngmpeon.app/api/app";

/// Where to send requests: always ngmpeon.app, except in a development
/// build, which may point at a local NGM Peon (NGM_PEON_URL).
fn base() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("NGM_PEON_URL") {
        return format!("{}/api/app", url.trim_end_matches('/'));
    }
    BASE.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Guild {
    pub region: String,
    pub name: String,
    /// "gm", "officer", "member", or none (no linked characters there now)
    pub role: Option<String>,
}

#[derive(Debug)]
pub enum Error {
    /// The key isn't (or is no longer) valid: connect again.
    NotConnected(String),
    /// An update for a guild this account can't send to: the guild doesn't
    /// use NGM Peon, or none of the account's linked characters are in it
    /// (an alt's guild). Not a failure: shown, and not sent again.
    NotHere(String),
    /// Something NGM Peon said, or the network: show it.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotConnected(m) | Error::NotHere(m) | Error::Other(m) => f.write_str(m),
        }
    }
}

fn client() -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .user_agent(concat!("NGM-Desktop/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .https_only(!cfg!(debug_assertions))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| Error::Other(format!("Couldn't start: {e}")))
}

#[derive(Deserialize)]
struct Problem {
    error: String,
}

async fn fail(r: reqwest::Response) -> Error {
    let status = r.status();
    let msg = r
        .json::<Problem>()
        .await
        .map(|p| p.error)
        .unwrap_or_else(|_| format!("NGM Peon answered {status}."));
    if status == reqwest::StatusCode::UNAUTHORIZED {
        Error::NotConnected(msg)
    } else {
        Error::Other(msg)
    }
}

fn offline(e: reqwest::Error) -> Error {
    Error::Other(if e.is_timeout() {
        "NGM Peon didn't answer in time. Check your internet connection.".into()
    } else {
        "Couldn't reach NGM Peon. Check your internet connection.".into()
    })
}

/// A one-time code from the dashboard for this computer's key.
pub async fn link(code: &str, name: &str) -> Result<String, Error> {
    #[derive(Deserialize)]
    struct Linked {
        key: String,
    }
    let r = client()?
        .post(format!("{}/link", base()))
        .json(&serde_json::json!({ "code": code, "name": name }))
        .send()
        .await
        .map_err(offline)?;
    if !r.status().is_success() {
        return Err(fail(r).await);
    }
    let k: Linked = r
        .json()
        .await
        .map_err(|_| Error::Other("NGM Peon's answer didn't make sense.".into()))?;
    if !k.key.starts_with("ngmd_") || k.key.len() > 100 {
        return Err(Error::Other("NGM Peon's answer didn't make sense.".into()));
    }
    Ok(k.key)
}

/// The guilds this account is linked in.
pub async fn me(key: &str) -> Result<Vec<Guild>, Error> {
    #[derive(Deserialize)]
    struct Me {
        guilds: Vec<Guild>,
    }
    let r = client()?
        .get(format!("{}/me", base()))
        .bearer_auth(key)
        .send()
        .await
        .map_err(offline)?;
    if !r.status().is_success() {
        return Err(fail(r).await);
    }
    let m: Me = r
        .json()
        .await
        .map_err(|_| Error::Other("NGM Peon's answer didn't make sense.".into()))?;
    Ok(m.guilds)
}

/// What NGM Peon took from an update.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sent {
    pub guild: String,
    pub role: String,
    pub stored: u32,
    pub unchanged: u32,
    pub refused: u32,
    pub ranks: bool,
    /// NGM Peon took the game's resets and holidays (they changed); older
    /// NGM Peon versions don't say
    #[serde(default)]
    pub calendar: bool,
}

/// Step 2: an update code from NGM Addon's saved data.
pub async fn update(key: &str, code: &str) -> Result<Sent, Error> {
    let r = client()?
        .post(format!("{}/update", base()))
        .bearer_auth(key)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .map_err(offline)?;
    if !r.status().is_success() {
        let status = r.status();
        return Err(match fail(r).await {
            // 404: the guild isn't linked to NGM Peon; 403: none of this
            // account's linked characters are in it
            Error::Other(m) if not_here(status) => Error::NotHere(m),
            e => e,
        });
    }
    r.json()
        .await
        .map_err(|_| Error::Other("NGM Peon's answer didn't make sense.".into()))
}

fn not_here(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::FORBIDDEN
}

/// Step 3: NGM Peon's code for the addon, for one guild. None when it hasn't
/// changed since `etag` (NGM Peon answers 304).
pub async fn data(key: &str, region: &str, guild: &str, etag: Option<&str>) -> Result<Option<(String, String)>, Error> {
    #[derive(Deserialize)]
    struct Data {
        code: String,
    }
    let mut req = client()?
        .get(format!("{}/data", base()))
        .query(&[("region", region), ("guild", guild)])
        .bearer_auth(key);
    if let Some(e) = etag {
        req = req.header("if-none-match", e);
    }
    let r = req.send().await.map_err(offline)?;
    if r.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    if !r.status().is_success() {
        return Err(fail(r).await);
    }
    let etag = r
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let d: Data = r
        .json()
        .await
        .map_err(|_| Error::Other("NGM Peon's answer didn't make sense.".into()))?;
    Ok(Some((d.code, etag)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guild_it_cant_send_to_is_skipped_not_failed() {
        assert!(not_here(reqwest::StatusCode::NOT_FOUND)); // not linked to NGM Peon
        assert!(not_here(reqwest::StatusCode::FORBIDDEN)); // not linked there
        assert!(!not_here(reqwest::StatusCode::TOO_MANY_REQUESTS));
        assert!(!not_here(reqwest::StatusCode::BAD_REQUEST));
    }
}
