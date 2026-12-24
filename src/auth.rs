//! Environment credentials are consumed only on first initialization.
//! Recovery requires write access to the monitor's private directory.
mod storage;
use crate::{ApiError, Reply, Shared, config};
use anyhow::Result;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs,
    path::Path,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn digest(value: &str) -> String {
    Sha256::digest(value)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn reset(path: &Path) -> Result<()> {
    let code = random()?;
    config::write(
        &path.with_added_extension("reset"),
        &format!("{} {}", chrono::Utc::now().timestamp() + 600, digest(&code)),
    )?;
    println!("{code}");
    Ok(())
}

#[derive(Default)]
pub struct Auth {
    hash: Option<String>,
    locked: bool,
    sessions: VecDeque<(String, Instant)>,
    next: Option<Instant>,
}

impl Auth {
    pub fn check(path: &Path) -> Result<()> {
        storage::check(path)
    }
    pub fn load(path: &Path, seed: &str, updating: bool) -> Self {
        match storage::initialize(path, seed, updating) {
            Ok(hash) => Self {
                hash,
                ..Self::default()
            },
            Err(_) => {
                crate::log::record(
                    path.parent().unwrap(),
                    "Cannot read dashboard credentials. Monitoring continues. Use --reset-password to restore access.",
                );
                Self {
                    locked: true,
                    ..Self::default()
                }
            }
        }
    }
    #[cfg(any(windows, test))]
    pub fn finish_migration(&self, path: &Path) {
        if !self.locked
            && !path.with_added_extension("auth.sqlite3").exists()
            && storage::write(path, self.hash.as_deref(), false).is_err()
        {
            crate::log::record(
                path.parent().unwrap(),
                "Password migration deferred until restart",
            );
        }
    }
    pub fn passwordless(&self) -> bool {
        !self.locked && self.hash.is_none()
    }
    pub fn local_only(&self) -> bool {
        self.hash.is_none()
    }
    pub fn valid(&self, value: &str) -> bool {
        self.sessions
            .iter()
            .any(|(token, at)| at.elapsed() < Duration::from_secs(43200) && equal(value, token))
    }
}

fn equal(left: &str, right: &str) -> bool {
    !right.is_empty() && bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

#[derive(Deserialize)]
pub struct Login {
    password: Option<String>,
    code: Option<String>,
}

pub async fn passwordless(State(app): State<Shared>) -> Json<bool> {
    Json(app.lock().await.auth.passwordless())
}

fn failure(_: impl std::fmt::Display) -> ApiError {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Cannot access password storage".into(),
    )
}

fn hash_password(password: &str) -> Result<String> {
    let mut salt = [0; 16];
    getrandom::fill(&mut salt)?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| anyhow::anyhow!("Invalid salt"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| anyhow::anyhow!("Cannot hash password"))
}

pub async fn create(
    State(app): State<Shared>,
    headers: axum::http::HeaderMap,
    Json(input): Json<Login>,
) -> Reply {
    authenticate(app, input, Some(headers)).await
}

pub async fn login(State(app): State<Shared>, Json(input): Json<Login>) -> Reply {
    authenticate(app, input, None).await
}

async fn authenticate(app: Shared, input: Login, setup: Option<axum::http::HeaderMap>) -> Reply {
    let invalid = || {
        (
            StatusCode::UNAUTHORIZED,
            "Invalid password or recovery code".into(),
        )
    };
    let mut server = app.lock().await;
    let old = server.auth.hash.clone();
    if let Some(headers) = &setup {
        server.authorize(headers)?;
        if !server.auth.passwordless() || input.code.is_some() {
            return Err(invalid());
        }
    } else if server.auth.passwordless() && input.code.is_none() && input.password.is_none() {
        return issue(&mut server.auth);
    }
    let password = input.password.ok_or_else(invalid)?;
    if server.auth.next.is_some_and(|t| t > Instant::now()) {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "Wait a moment before trying again.".into(),
        ));
    }
    server.auth.next = Some(Instant::now() + Duration::from_secs(1));
    let reset = server.path.with_added_extension("reset");
    let mut recovery = None;
    if let Some(code) = &input.code {
        let raw = fs::read_to_string(&reset).map_err(|_| invalid())?;
        let (expires, hash) = raw.split_once(' ').ok_or_else(invalid)?;
        if expires.parse::<i64>().unwrap_or(0) <= chrono::Utc::now().timestamp()
            || !equal(&digest(code), hash)
        {
            return Err(invalid());
        }
        recovery = Some(raw);
    }
    let changing = setup.is_some() || recovery.is_some();
    if changing && !(12..=256).contains(&password.chars().count()) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Use a password of 12–256 characters.".into(),
        ));
    }
    drop(server);
    let expected = old.clone();
    let result = tokio::task::spawn_blocking(move || {
        if changing {
            return hash_password(&password).map(Some).map_err(failure);
        }
        let hash = PasswordHash::new(expected.as_deref().ok_or_else(invalid)?).map_err(failure)?;
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .map_err(|_| invalid())?;
        Ok(None)
    })
    .await
    .map_err(failure)??;
    let mut server = app.lock().await;
    if old != server.auth.hash {
        return Err(invalid());
    }
    if let Some(hash) = result {
        if let Some(headers) = &setup {
            server.authorize(headers)?;
        }
        if recovery.is_some() && fs::read_to_string(&reset).ok() != recovery {
            return Err(invalid());
        }
        if reset.try_exists().map_err(failure)? {
            fs::remove_file(reset).map_err(failure)?;
        }
        storage::write(&server.path, Some(&hash), true).map_err(failure)?;
        server.auth.hash = Some(hash);
        server.auth.locked = false;
        server.auth.sessions.clear();
    }
    server.auth.next = None;
    issue(&mut server.auth)
}

fn issue(auth: &mut Auth) -> Reply {
    let token = random().map_err(failure)?;
    if auth.sessions.len() >= 16 {
        auth.sessions.pop_front();
    }
    auth.sessions.push_back((token.clone(), Instant::now()));
    Ok(Json(json!({"token":token})))
}

pub async fn logout(State(app): State<Shared>, headers: axum::http::HeaderMap) -> Reply {
    let mut server = app.lock().await;
    server.authorize(&headers)?;
    let value = headers[axum::http::header::AUTHORIZATION].to_str().unwrap();
    server
        .auth
        .sessions
        .retain(|(token, _)| value != format!("Bearer {token}"));
    Ok(Json(json!({})))
}
