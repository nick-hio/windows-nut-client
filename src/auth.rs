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
    sync::Arc,
    time::{Duration, Instant},
};
#[cfg(windows)]
pub(crate) use storage::protect;
use subtle::ConstantTimeEq;

pub(crate) fn random() -> Result<String> {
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
    storage::check_reset(path)?;
    issue_code(&path.with_added_extension("reset"))
}

pub fn issue_code(path: &Path) -> Result<()> {
    let code = random()?;
    config::write(
        path,
        &format!("{} {}", chrono::Utc::now().timestamp() + 600, digest(&code)),
    )?;
    println!("{code}");
    Ok(())
}

#[derive(Default)]
pub struct Auth {
    hash: Option<String>,
    locked: bool,
    pending: Option<tempfile::NamedTempFile>,
    pinned: bool,
    sessions: VecDeque<(String, Instant)>,
    next: Option<Instant>,
    // Each hash takes 19 MB, and a busy PC can need longer than `next` allows.
    hashing: Arc<tokio::sync::Mutex<()>>,
}

// Snapshot only the state that must survive a restart. An initialized
// passwordless dashboard still needs its database to ignore old setup tokens.
#[derive(PartialEq)]
pub struct Identity(Option<String>, bool);

impl Identity {
    pub fn verify(&self, path: &Path) -> Result<()> {
        let saved = Auth::check(path)?;
        anyhow::ensure!(
            *self == saved.identity()?
                && (self.0.is_some() || path.with_added_extension("auth.sqlite3").try_exists()?),
            "Dashboard credentials changed or missing"
        );
        Ok(())
    }
}

impl Auth {
    pub fn identity(&self) -> Result<Identity> {
        anyhow::ensure!(
            !self.locked && self.pending.is_none(),
            "Dashboard credentials unavailable"
        );
        Ok(Identity(self.hash.clone(), self.pinned))
    }
    pub fn warn_if_open(&self) {
        if self.passwordless() {
            eprintln!("No dashboard password. Any local user can control shutdown.");
        }
    }

    #[cfg(windows)]
    pub fn seed_service(path: &Path, seed: &str) -> Result<()> {
        storage::initialize(path, seed, false)?.warn_if_open();
        Ok(())
    }
    pub fn check(path: &Path) -> Result<Self> {
        use anyhow::Context;
        let auth = storage::check(path)?;
        // v0.2.222 runs the staged --check while it still owns the lock.
        // Even passwordless monitors save an identity. Missing files are
        // valid for a fresh setup, but must not reseed a running monitor.
        if auth.passwordless() && !path.with_added_extension("auth.sqlite3").try_exists()? {
            match fs::File::open(path.with_added_extension("lock")) {
                Ok(file) => file.try_lock_shared().context(crate::Preflight(
                    "Restore the running monitor's dashboard credentials before updating.",
                ))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(auth)
    }
    pub fn load(path: &Path, seed: &str, updating: bool) -> Self {
        match storage::initialize(path, seed, updating) {
            Ok(auth) => auth,
            Err(error) => {
                let reason = error.downcast_ref::<crate::Preflight>().map_or(
                    "Cannot read dashboard credentials. Monitoring continues. Restart WNC to retry, then use --reset-password if needed.",
                    |e| e.0,
                );
                crate::log::record(path.parent().unwrap(), reason);
                Self {
                    locked: true,
                    ..Self::default()
                }
            }
        }
    }
    #[cfg(any(windows, test))]
    pub fn confirm_update(
        &mut self,
        path: &Path,
        accept: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let published = self.publish_pending(path)?;
        accept()?;
        if published {
            storage::remove_legacy(path);
        }
        Ok(())
    }
    #[cfg(any(windows, test))]
    pub fn publish_pending(&mut self, path: &Path) -> Result<bool> {
        use crate::Preflight;
        use anyhow::Context;
        anyhow::ensure!(!self.locked, Preflight("Dashboard credentials are locked"));
        if let Some(temp) = self.pending.take() {
            // Keep the old verifier until the helper accepts this monitor.
            // If interrupted, both generations can read matching credentials.
            self.locked = true;
            temp.persist_noclobber(path.with_added_extension("auth.sqlite3"))
                .context(Preflight("Cannot save dashboard credentials"))?;
            anyhow::ensure!(
                storage::check(path)
                    .context(Preflight("Cannot read back dashboard credentials"))?
                    .hash
                    == self.hash,
                Preflight("Saved dashboard credentials do not match")
            );
            self.locked = false;
            return Ok(true);
        }
        Ok(false)
    }
    #[cfg(windows)]
    pub fn locked(&self) -> bool {
        self.locked
    }
    pub fn passwordless(&self) -> bool {
        !self.locked && self.pending.is_none() && self.hash.is_none()
    }
    pub fn pin_nut(&self) -> bool {
        self.pinned || self.passwordless()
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

#[test]
fn staged_check_distinguishes_fresh_setup_from_missing_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    assert!(Auth::check(&path).unwrap().passwordless());
    let lock = fs::File::create(path.with_added_extension("lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(Auth::check(&path).is_err());
    assert!(!path.with_added_extension("auth.sqlite3").exists());
    assert!(Auth::load(&path, "", false).passwordless());
    assert!(Auth::check(&path).unwrap().passwordless());
    fs::remove_file(path.with_added_extension("auth.sqlite3")).unwrap();
    assert!(Auth::check(&path).is_err());
    drop(lock);
    assert!(Auth::check(&path).unwrap().passwordless());
}

pub fn valid_code(path: &Path, code: &str) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Some((expiry, hash)) = raw.split_once(' ') else {
        return false;
    };
    expiry
        .parse::<i64>()
        .is_ok_and(|at| at > chrono::Utc::now().timestamp())
        && equal(&digest(code), hash)
}

fn equal(left: &str, right: &str) -> bool {
    !right.is_empty() && bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

#[derive(Deserialize)]
pub struct Login {
    password: Option<String>,
    code: Option<String>,
}

pub async fn passwordless(
    State(app): State<Shared>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let server = app.lock().await;
    if server.auth.pending.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let passwordless = server.auth.passwordless();
    // Preserve the boolean response expected by older dashboards. Include
    // the marker in JSON on request so proxies cannot drop a custom header.
    if !query.contains_key("state") {
        return Ok(Json(json!(passwordless)));
    }
    let marker = if server.updates.restarting {
        "installing"
    } else {
        &server.updates.update_id
    };
    let mut state = json!({"passwordless": passwordless, "marker": marker});
    // Limit the public version notice to the dashboard's reconnect window.
    if server
        .updates
        .accepted_at
        .is_some_and(|at| at.elapsed() < Duration::from_secs(90))
    {
        state["updated_to"] = crate::updates::CURRENT.into();
    }
    Ok(Json(state))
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
    if server.auth.pending.is_some() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Finishing update. Reconnect shortly.".into(),
        ));
    }
    let old = server.auth.hash.clone();
    if let Some(headers) = &setup {
        server.authorize(headers)?;
        if !server.auth.passwordless() {
            return Err((
                StatusCode::CONFLICT,
                "A password is already set. Sign out and select “Forgot password?” to change it."
                    .into(),
            ));
        }
        if input.code.is_some() {
            return Err(invalid());
        }
    } else if server.auth.passwordless() && input.code.is_none() && input.password.is_none() {
        return issue(&mut server.auth);
    }
    if server.auth.locked && input.code.is_none() {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Dashboard access is locked. Check monitor.log for recovery steps.".into(),
        ));
    }
    let password = input.password.ok_or_else(invalid)?;
    let hashing = server.auth.hashing.clone().try_lock_owned();
    if hashing.is_err() || server.auth.next.is_some_and(|t| t > Instant::now()) {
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
        // Held here because a client that disconnects does not stop the hash.
        let _hashing = hashing;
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
        // Setting a password from an open session does not establish
        // ownership of credentials in the private directory, even if added later.
        let pinned = setup.is_some();
        let temp = storage::prepare(&server.path, Some(&hash), pinned).map_err(failure)?;
        // Consume the code first so a crash after commit cannot leave it valid.
        if reset.try_exists().map_err(failure)? {
            fs::remove_file(reset).map_err(failure)?;
        }
        if !storage::publish(&server.path, temp, true).map_err(|_| (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot save password. Check permissions, file locks and database compatibility. If you used a recovery code, generate a new one.".into(),
        ))? {
            // The new verifier is on disk but a restart would see a conflict.
            server.auth = Auth {
                locked: true,
                ..Auth::default()
            };
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Cannot remove the legacy .password file. Check permissions and file locks, then run --reset-password again.".into(),
            ));
        }
        server.auth.pinned = pinned;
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

#[test]
fn a_login_must_wait_for_the_previous_hash_even_after_its_client_left() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(check_cancelled_login());
}

#[cfg(test)]
async fn check_cancelled_login() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let raw = include_str!("../config.example.yaml").to_owned();
    let secrets = Arc::new(config::Secrets::test());
    let app: Shared = Arc::new(tokio::sync::Mutex::new(crate::Server {
        config: Arc::new(config::parse(&raw, &secrets).unwrap()),
        live: Default::default(),
        worker: tokio::spawn(async {}),
        observers: Vec::new(),
        archive: None,
        auth: Auth {
            hash: Some(hash_password("correct password").unwrap()),
            ..Auth::default()
        },
        updates: crate::updates::State::new(tokio::sync::watch::channel(false).0, &path, false),
        hooks: Default::default(),
        path,
        secrets,
        raw,
    }));
    let attempt = || {
        let password = Some("correct password".into());
        login(
            State(app.clone()),
            Json(Login {
                password,
                code: None,
            }),
        )
    };
    // Hold the only blocking worker until the cancelled login has queued its
    // hash. This makes the test independent of how fast the hash completes.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let blocker = tokio::task::spawn_blocking(move || held.recv());
    tokio::select! {
        biased;
        _ = attempt() => panic!("Hash finished before the worker was released"),
        _ = std::future::ready(()) => {}
    }
    app.lock().await.auth.next = None;
    let rejected = tokio::time::timeout(Duration::from_secs(5), attempt())
        .await
        .expect("Overlapping login queued a second hash");
    assert_eq!(rejected.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
    release.send(()).unwrap();
    blocker.await.unwrap().unwrap();
    let hashing = app.lock().await.auth.hashing.clone();
    drop(hashing.lock().await);
    assert!(attempt().await.is_ok());
    // A finished login must not delay the next one.
    assert!(attempt().await.is_ok());
}
