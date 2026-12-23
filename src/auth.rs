//! The bootstrap credential stops working once a password is set.
//! Recovery requires write access to the monitor's private directory.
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
    sessions: VecDeque<(String, Instant)>,
    next: Option<Instant>,
}

impl Auth {
    pub fn load(path: &Path) -> Result<Self> {
        let file = path.with_added_extension("password");
        let hash = file
            .try_exists()?
            .then(|| fs::read_to_string(file))
            .transpose()?;
        Ok(Self {
            hash,
            ..Self::default()
        })
    }
    pub fn valid(&self, value: &str, bootstrap: &str) -> bool {
        if self.hash.is_none() && equal(value, bootstrap) {
            return true;
        }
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
    password: String,
    code: Option<String>,
}

pub async fn setup(State(app): State<Shared>) -> Json<bool> {
    Json(app.lock().await.auth.hash.is_none())
}

fn failure(_: impl std::fmt::Display) -> ApiError {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Cannot access password storage".into(),
    )
}

pub async fn login(State(app): State<Shared>, Json(input): Json<Login>) -> Reply {
    let invalid = || {
        (
            StatusCode::UNAUTHORIZED,
            "Invalid password or setup / recovery code".into(),
        )
    };
    let mut server = app.lock().await;
    if server.auth.next.is_some_and(|t| t > Instant::now()) {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "Wait a moment before trying again.".into(),
        ));
    }
    server.auth.next = Some(Instant::now() + Duration::from_secs(1));
    let old = server.auth.hash.clone();
    let reset = server.path.with_added_extension("reset");
    let mut recovery = None;
    if let Some(code) = &input.code {
        if old.is_some() || !equal(code, server.secrets.get("WNC_ADMIN_TOKEN")) {
            let raw = fs::read_to_string(&reset).map_err(|_| invalid())?;
            let (expires, hash) = raw.split_once(' ').ok_or_else(invalid)?;
            if expires.parse::<i64>().unwrap_or(0) <= chrono::Utc::now().timestamp()
                || !equal(&digest(code), hash)
            {
                return Err(invalid());
            }
            recovery = Some(raw);
        }
        if !(12..=256).contains(&input.password.chars().count()) {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Use a password of 12–256 characters.".into(),
            ));
        }
    } else if old.is_none() || input.password.chars().count() > 256 {
        return Err(invalid());
    }
    drop(server);
    let expected = old.clone();
    let result = tokio::task::spawn_blocking(move || {
        let argon = Argon2::default();
        if input.code.is_some() {
            let salt = SaltString::encode_b64(&random().ok()?.as_bytes()[..32]).ok()?;
            Some(Some(
                argon
                    .hash_password(input.password.as_bytes(), &salt)
                    .ok()?
                    .to_string(),
            ))
        } else {
            argon
                .verify_password(
                    input.password.as_bytes(),
                    &PasswordHash::new(expected.as_deref()?).ok()?,
                )
                .ok()?;
            Some(None)
        }
    })
    .await
    .map_err(failure)?
    .ok_or_else(invalid)?;
    let mut server = app.lock().await;
    if old != server.auth.hash {
        return Err(invalid());
    }
    if let Some(hash) = result {
        if recovery.is_some() && fs::read_to_string(&reset).ok() != recovery {
            return Err(invalid());
        }
        if reset.try_exists().map_err(failure)? {
            fs::remove_file(reset).map_err(failure)?;
        }
        config::write(&server.path.with_added_extension("password"), &hash).map_err(failure)?;
        server.auth.hash = Some(hash);
        server.auth.sessions.clear();
    }
    let token = random().map_err(failure)?;
    if server.auth.sessions.len() >= 16 {
        server.auth.sessions.pop_front();
    }
    server
        .auth
        .sessions
        .push_back((token.clone(), Instant::now()));
    server.auth.next = None;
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
