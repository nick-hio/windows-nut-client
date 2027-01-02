mod auth;
mod config;
mod credentials;
#[cfg(all(windows, not(feature = "test-recorder")))]
mod desktop;
mod diagnostics;
mod history;
mod hooks;
mod log;
mod monitor;
mod nut;
#[cfg(windows)]
mod ready;
mod reasons;
mod secondary;
#[cfg(windows)]
mod service;
#[cfg(all(windows, not(feature = "test-recorder")))]
mod suspend;
#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
mod tray;
mod updates;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use clap::Parser;
use config::{Config, Secrets};
use monitor::Live;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use tokio::{net::TcpListener, sync::Mutex as AsyncMutex, task::JoinHandle};

#[derive(Parser)]
#[command(about = "Monitor a UPS and serve the Windows NUT Client dashboard ")]
struct Args {
    #[cfg(all(windows, not(feature = "test-recorder")))]
    #[arg(long, hide=true, exclusive=true, value_parser=["sleep","hibernate"])]
    suspend_helper: Option<String>,
    #[cfg(all(windows, not(feature = "test-recorder")))]
    #[arg(long, hide = true, conflicts_with = "edit_hooks", requires_all = ["config", "ready_event", "config_hash"])]
    install_service: Option<u32>,
    #[cfg(all(windows, not(feature = "test-recorder")))]
    #[arg(long, hide = true, requires = "install_service")]
    config_hash: Option<String>,
    #[cfg(all(windows, not(feature = "test-recorder")))]
    #[arg(
        long,
        hide = true,
        requires = "install_service",
        conflicts_with = "port"
    )]
    preferred_port: Option<u16>,
    #[cfg(windows)]
    #[arg(long, hide = true, exclusive = true)]
    seed_service: Option<PathBuf>,
    /// YAML file (default: config.yaml beside this executable)
    #[arg(long)]
    config: Option<PathBuf>,
    /// Dashboard and read-only power API port
    #[arg(long)]
    port: Option<u16>,
    /// Print a single-use password recovery code, valid for ten minutes
    #[arg(long)]
    reset_password: bool,
    /// Print a hooks editor code valid for ten minutes
    #[arg(long, conflicts_with_all = ["reset_password", "service", "check"])]
    edit_hooks: bool,
    /// Run under the Windows Service Control Manager
    #[arg(long)]
    service: bool,
    #[cfg(windows)]
    #[arg(long, hide = true, conflicts_with = "edit_hooks")]
    finish_update: Option<PathBuf>,
    #[cfg(windows)]
    #[arg(long, hide = true)]
    ready_event: Option<String>,
    /// Keep the monitor attached to the terminal without a desktop window or tray
    #[arg(long)]
    no_window: bool,
    /// Validate settings and exit without monitoring or requesting shutdown
    #[arg(long)]
    check: bool,
    #[arg(long, hide = true, requires = "check")]
    check_service: bool,
    /// Required in the integration-only build. This binary cannot shut down Windows.
    #[cfg(feature = "test-recorder")]
    #[arg(long, required = true)]
    record_shutdown: bool,
}

struct Server {
    path: PathBuf,
    secrets: Arc<Secrets>,
    raw: String,
    config: Arc<Config>,
    live: Arc<Mutex<Live>>,
    worker: JoinHandle<()>,
    observers: Vec<monitor::Observer>,
    archive: Option<history::Archive>,
    auth: auth::Auth,
    updates: updates::State,
    hooks: hooks::Hooks,
}

// Serialize points directly without building a JSON object for each reading.
#[derive(serde::Serialize)]
struct Status {
    #[serde(flatten)]
    summary: Value,
    history: Vec<history::Point>,
}

impl Server {
    fn worker(
        path: &std::path::Path,
        secrets: &Arc<Secrets>,
        config: &Arc<Config>,
        history: history::History,
        hooks: &hooks::Hooks,
        observers: &[monitor::Observer],
    ) -> (Arc<Mutex<Live>>, JoinHandle<()>) {
        let mut state = Live::with_history(history);
        state.hooks = hooks.clone();
        if config.backups().next().is_some() {
            state.set_backups(observers);
        }
        let live = Arc::new(Mutex::new(state));
        let worker = tokio::spawn(monitor::run(
            config.clone(),
            secrets.clone(),
            path.parent().unwrap().to_owned(),
            live.clone(),
        ));
        (live, worker)
    }

    async fn sync_observers(
        observers: &mut Vec<monitor::Observer>,
        config: &Config,
        archive: Option<&history::Archive>,
        secrets: &Arc<Secrets>,
    ) {
        // Stop removed targets before starting replacements. Retain readings
        // and polling schedules across unrelated edits and reorderings.
        let mut previous = std::mem::take(observers);
        for observer in &mut previous {
            if !config
                .additional
                .iter()
                .any(|n| observer.nut.same_poll(n) && observer.interval == config.interval(n))
            {
                observer.stop().await;
            }
        }
        for nut in &config.additional {
            let history =
                if let Some(index) = previous.iter().position(|o| o.nut.source() == nut.source()) {
                    let mut observer = previous.swap_remove(index);
                    if observer.nut.same_poll(nut) && observer.interval == config.interval(nut) {
                        observer.nut = nut.clone();
                        observers.push(observer);
                        continue;
                    }
                    // Preserve the last timestamp across authentication and interval edits.
                    std::mem::take(&mut observer.live.lock().unwrap().history)
                } else {
                    history::History::for_monitor(archive, nut)
                };
            observers.push(monitor::Observer::start(
                nut,
                config.interval(nut),
                secrets.clone(),
                history,
            ));
        }
    }

    fn authorize(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        if headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok()?.strip_prefix("Bearer "))
            .is_some_and(|v| self.auth.valid(v))
        {
            Ok(())
        } else {
            Err((StatusCode::UNAUTHORIZED, "Invalid token".into()))
        }
    }

    fn revision(&self) -> String {
        config::digest(&self.raw)
    }

    fn status(&self, include_variables: bool, since: Option<&str>, source: Option<&str>) -> Status {
        let live = self.live.lock().unwrap();
        let telemetry = live.telemetry(&self.config);
        let backup_poll = live
            .feed_poll_started
            .filter(|_| telemetry.is_some_and(|s| !s.mains_restored()));
        let rechecking_backup = backup_poll.is_some() && live.on_backup && live.checking_feeds();
        let sample = telemetry.cloned().unwrap_or_default();
        let mut active_backup = None;
        let decision = live.decision(&self.config);
        let changes = live.history.since(since.unwrap_or_default());
        let controls = live.controls(&self.config);
        let registration = live.registration.clone();
        let error = (sample.power == nut::Power::Unknown)
            .then(|| live.read_error(&self.config).map(str::to_owned))
            .flatten();
        let shutdown_error = live.shutdown_error.clone();
        drop(live);
        let nut = &self.config.nut;
        let additional: Vec<_> = self
            .observers
            .iter()
            .map(|observer| {
                let n = &observer.nut;
                let state = observer.live.lock().unwrap();
                let reading = state.current_at(if n.backup_priority.is_some() {
                    self.config.main_interval()
                } else {
                    observer.interval
                });
                // Keep individual readings visible, but only credit a feed
                // that has answered in this cycle, even during a slow poll.
                if backup_poll.is_some_and(|start| state.replied_since(start))
                    && let Some(rank) = n.backup_priority
                    && monitor::backup_available(&reading)
                    && active_backup.is_none_or(|(priority, _)| rank < priority)
                {
                    active_backup = Some((rank, n));
                }
                let details = include_variables && source == Some(n.source().as_str());
                json!({
                    "host":n.host, "port":n.port, "ups":n.ups, "backup_priority":n.backup_priority,
                    "state":reading, "nut_error":state.error,
                    "variables":details.then_some(reading.variables.as_ref()),
                    "variables_truncated":reading.truncated
                })
            })
            .collect();
        // A backup can answer between the main snapshot and its own.
        let (decision, controls) = if active_backup.is_some()
            && matches!(
                decision.action,
                monitor::Action::Pending
                    | monitor::Action::DryRun
                    | monitor::Action::AwaitingMetric
            ) {
            (monitor::Decision::default(), None)
        } else {
            (decision, controls)
        };
        let active_backup = active_backup.map(|(rank, n)| {
            json!({
                "ups": n.ups, "host": n.host, "port": n.port, "backup_priority": rank
            })
        });
        let mut summary = json!({
            "additional":additional, "active_backup":active_backup,
            "checking_backup":rechecking_backup && active_backup.is_none(),
            "controls":controls, "registration":registration, "secondary":nut.secondary,
            "variables":(include_variables && source.is_none()).then_some(sample.variables.as_ref()),
            "variable_count":sample.variables.len(), "variables_truncated":sample.truncated,
            "updates":self.updates.status(),"archive_available":self.archive.as_ref().is_some_and(history::Archive::available),
            "state":sample, "nut_error":error, "rules":self.config.shutdown, "host":nut.host,"port":nut.port, "ups":nut.ups,
            "dry_run":self.config.shutdown.dry_run, "force":self.config.shutdown.force,
            "action":decision.action, "generated_at_ms":chrono::Utc::now().timestamp_millis(),
            "remaining_seconds":decision.remaining_seconds,"shutdown_error":shutdown_error
        });
        if since.is_some() {
            summary["history_cursor"] = json!(changes.cursor);
            summary["history_keep"] = json!(changes.keep);
        }
        Status {
            summary,
            history: changes.history,
        }
    }

    fn document(&self) -> Json<Value> {
        Json(json!({
            "yaml": self.raw, "config": *self.config, "revision": self.revision(),
            "missing_credentials": self.config.devices().filter(|n| n.password.is_none())
                .filter_map(|n| n.credential.as_ref()).collect::<Vec<_>>(),
            "desktop": has_desktop(),"reasons":reasons::choices()
        }))
    }
}

#[test]
fn status_keeps_summary_fields_and_full_history_at_the_top_level() {
    let mut history = history::History::default();
    let mut sample = nut::Sample {
        power: nut::Power::OnBattery,
        battery_percent: Some(80.5),
        ..Default::default()
    };
    history.record(1000, &sample, 1);
    sample.battery_percent = Some(80.0);
    history.record(2000, &sample, 1);

    let status = Status {
        summary: json!({"action": "pending", "variables": null}),
        history: history.snapshot(),
    };
    let expected = json!({
        "action": "pending",
        "variables": null,
        "history": [
            {"at": 1000, "power": "on_battery", "battery": 80.5, "load": null, "gap": false, "update": null},
            {"at": 2000, "power": "on_battery", "battery": 80.0, "load": null, "gap": false, "update": null}
        ]
    });
    let bytes = serde_json::to_vec(&status).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    assert_eq!(json!(status), expected);
}

type Shared = Arc<AsyncMutex<Server>>;
type ApiError = (StatusCode, String);
type Reply<T = Value> = Result<Json<T>, ApiError>;

async fn power(State(app): State<Shared>) -> Result<Json<nut::Sample>, StatusCode> {
    let server = app.lock().await;
    if !server.config.power_api_enabled {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(
        server
            .live
            .lock()
            .unwrap()
            .telemetry(&server.config)
            .cloned()
            .unwrap_or_default(),
    ))
}

#[derive(Deserialize)]
struct StatusOptions {
    #[serde(default)]
    variables: bool,
    source: Option<String>,
    /// The `history_cursor` of the last reply, or empty for the first request.
    since: Option<String>,
}

async fn status(
    State(app): State<Shared>,
    headers: HeaderMap,
    axum::extract::Query(options): axum::extract::Query<StatusOptions>,
) -> Reply<Status> {
    let server = app.lock().await;
    server.authorize(&headers)?;
    Ok(Json(server.status(
        options.variables,
        options.since.as_deref(),
        options.source.as_deref(),
    )))
}

#[derive(Deserialize)]
struct CountdownChange {
    id: u64,
    choice: monitor::Choice,
}

async fn countdown(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(change): Json<CountdownChange>,
) -> Reply<Status> {
    let server = app.lock().await;
    server.authorize(&headers)?;
    let message = match change.choice {
        monitor::Choice::Extend => "Extended countdown by 60 seconds",
        monitor::Choice::Now => "Requested immediate action after UPS confirmation",
    };
    if !server
        .live
        .lock()
        .unwrap()
        .choose(&server.config, change.id, change.choice)
    {
        return Err((
            StatusCode::CONFLICT,
            "Countdown changed or no longer active".into(),
        ));
    }
    log::record(server.path.parent().unwrap(), message);
    Ok(Json(server.status(false, None, None)))
}

async fn load(State(app): State<Shared>, headers: HeaderMap) -> Reply {
    let server = app.lock().await;
    server.authorize(&headers)?;
    Ok(server.document())
}

#[derive(Deserialize)]
struct Edit {
    revision: String,
    yaml: Option<String>,
    config: Option<Config>,
    #[serde(default)]
    monitor_only: bool,
    #[serde(default)]
    passwords: std::collections::BTreeMap<usize, String>,
}

impl Edit {
    fn parse(&mut self, server: &Server, saving: bool) -> Result<(String, Config), ApiError> {
        let invalid = |msg| (StatusCode::UNPROCESSABLE_ENTITY, msg);
        if !self.passwords.is_empty() {
            let Some(config) = &mut self.config else {
                return Err(invalid("Use the connection form to set passwords".into()));
            };
            if self.yaml.is_some() {
                return Err(invalid("Use the connection form to set passwords".into()));
            }
            for (&index, password) in &self.passwords {
                let Some(n) = config.devices_mut().nth(index) else {
                    return Err(invalid("Unknown UPS".into()));
                };
                if !n.authenticate
                    || password.is_empty()
                    || password.chars().any(char::is_control)
                    || password.len() > 1024
                {
                    return Err(invalid(
                        "Use a printable UPS password of up to 1024 bytes".into(),
                    ));
                }
                n.credential =
                    Some(auth::random().map_err(|_| invalid("Cannot create credential".into()))?);
            }
        }
        let raw = match (&self.yaml, &self.config) {
            (Some(raw), _) => config::normalize(raw),
            (_, Some(config)) => config::block_yaml(config).map_err(|e| invalid(e.to_string()))?,
            _ => return Err(invalid("Provide a configuration".into())),
        };
        let mut config =
            config::parse(&raw, &server.secrets).map_err(|e| invalid(e.to_string()))?;
        for (index, n) in config.devices_mut().enumerate() {
            if let Some(id) = &n.credential {
                n.password = if let Some(password) = self.passwords.get(&index) {
                    Some(password.clone())
                } else {
                    // An unavailable login must not prevent unrelated edits.
                    // Only preserve the reference at the same endpoint.
                    let saved = server
                        .config
                        .devices()
                        .find(|saved| {
                            saved.credential.as_ref() == Some(id)
                                && saved.same_server(n)
                                && saved.ups == n.ups
                        })
                        .ok_or_else(|| {
                            invalid(
                                "Use the original host, port and UPS name or re-enter the password."
                                    .into(),
                            )
                        })?;
                    // A probe only connects to the first device. For saves,
                    // preserve existing failures but never activate a broken login.
                    let needs_login = if saving {
                        !saved.authenticate
                            || (index == 0 && saved != &server.config.nut)
                            || (n.backup_priority.is_some() && saved.backup_priority.is_none())
                    } else {
                        index == 0
                    };
                    if needs_login && n.authenticate && saved.password.is_none() {
                        return Err(invalid("Re-enter the missing UPS password.".into()));
                    }
                    saved.password.clone()
                };
            }
        }
        // Protect saves too, including an unauthenticated host change followed
        // by a second request that enables authentication.
        let saved = &server.config.nut;
        // Discovery and connection tests put the selected device in nut.
        // Enforce the same shared-login restriction as a complete config.
        if !saving
            && self.monitor_only
            && config.nut.authenticate
            && config.nut.credential.is_none()
            && !config.nut.same_server(saved)
        {
            return Err((
                StatusCode::FORBIDDEN,
                "Enter a username and password for devices on another NUT server".into(),
            ));
        }
        if server.auth.pin_nut()
            && server.secrets.has_nut_login()
            && (saving || !self.monitor_only)
            && !config.nut.same_server(saved)
        {
            return Err((StatusCode::FORBIDDEN,
                "Shared environment credentials lock the main NUT server. Edit the local YAML and restart WNC, or complete password recovery.".into()));
        }
        if config
            .shutdown
            .reason
            .as_ref()
            .is_some_and(|r| !reasons::choices().contains_key(r))
        {
            return Err(invalid("Unsupported shutdown reason".into()));
        }
        Ok((raw, config))
    }
}

async fn probe<T: serde::Serialize>(operation: impl Future<Output = Result<T>>) -> Reply {
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), operation)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "NUT timed out".into()))?
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!(result)))
}

async fn discover(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(mut edit): Json<Edit>,
) -> Reply {
    // Discovery needs only the proposed endpoint and authentication.
    if let Some(config) = &mut edit.config
        && (config.nut.ups.is_empty() || config.nut.credential.is_none())
    {
        config.nut.ups = "unused".into();
    }
    let (config, secrets) = {
        let server = app.lock().await;
        server.authorize(&headers)?;
        (edit.parse(&server, false)?.1, server.secrets.clone())
    };
    probe(nut::discover(&config.nut, &secrets)).await
}

#[derive(Deserialize)]
struct DescriptionOptions {
    source: Option<String>,
}

async fn description(
    State(app): State<Shared>,
    axum::extract::Query(options): axum::extract::Query<DescriptionOptions>,
    headers: HeaderMap,
    Json(key): Json<String>,
) -> Reply {
    let server = app.lock().await;
    server.authorize(&headers)?;
    let nut = match options.source {
        None => &server.config.nut,
        Some(source) => server
            .config
            .additional
            .iter()
            .find(|n| n.source() == source)
            .ok_or_else(|| (StatusCode::CONFLICT, "UPS no longer monitored".into()))?,
    }
    .clone();
    let secrets = server.secrets.clone();
    drop(server);
    probe(nut::description(&nut, &secrets, &key)).await
}

async fn test_connection(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(mut edit): Json<Edit>,
) -> Reply {
    let (config, secrets) = {
        let server = app.lock().await;
        server.authorize(&headers)?;
        (edit.parse(&server, false)?.1, server.secrets.clone())
    };
    monitor::read(&config.nut, &secrets)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({"connected":true})))
}

async fn save(State(app): State<Shared>, headers: HeaderMap, Json(edit): Json<Edit>) -> Reply {
    // Complete the worker swap even if the browser disconnects during a save.
    tokio::spawn(apply_edit(app, headers, edit))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Cannot apply configuration".into(),
            )
        })?
}

#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
const HIBERNATION_WARNING: &str =
    "Hibernation unavailable. Check powercfg /a or choose another action.";

#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
fn hibernation_unavailable(action: config::PowerAction, available: impl FnOnce() -> bool) -> bool {
    action == config::PowerAction::Hibernate && !available()
}

#[test]
fn only_warn_for_unsupported_hibernation() {
    use config::PowerAction::*;
    for action in [Shutdown, Sleep] {
        assert!(!hibernation_unavailable(action, || panic!(
            "Unexpected power check"
        )));
    }
    assert!(!hibernation_unavailable(Hibernate, || true));
    assert!(hibernation_unavailable(Hibernate, || false));
    assert!(HIBERNATION_WARNING.contains("powercfg /a"));
}

async fn apply_edit(app: Shared, headers: HeaderMap, mut edit: Edit) -> Reply {
    let mut server = app.lock().await;
    server.authorize(&headers)?;
    if server.updates.restarting {
        return Err((StatusCode::CONFLICT, "Restarting for update".into()));
    }
    let (raw, config) = edit.parse(&server, true)?;
    #[cfg(all(windows, not(feature = "test-recorder")))]
    if !config.shutdown.dry_run
        && (server.config.shutdown.dry_run
            || server.config.shutdown.action != config.shutdown.action)
        && hibernation_unavailable(config.shutdown.action, suspend::hibernate_available)
    {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, HIBERNATION_WARNING.into()));
    }
    let io_error = |_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot access configuration directory".into(),
        )
    };
    if edit.revision != server.revision()
        || config::read(&server.path).map_err(io_error)? != server.raw
    {
        return Err((
            StatusCode::CONFLICT,
            "Configuration changed. Reload or restart after external edits.".into(),
        ));
    }
    config::write(&server.path.with_added_extension("bak"), &server.raw).map_err(io_error)?;
    credentials::save(&server.path, &server.config, &config).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot save UPS credentials. Check Windows DPAPI and folder permissions.".into(),
        )
    })?;
    config::write(&server.path, &raw).map_err(io_error)?;
    #[cfg(all(windows, not(feature = "test-recorder")))]
    desktop::set_keep_running(config.keep_running_on_close);
    if let Some(archive) = &mut server.archive {
        archive.configure(&config);
    }
    // Backup edits require fresh readings, but the main UPS still owns
    // the outage, command history, countdowns and NUT registration.
    let backups_changed = !config.same_backups(&server.config);
    let restart = if config.nut.same_poll(&server.config.nut)
        && config.main_interval() == server.config.main_interval()
        && config.shutdown == server.config.shutdown
    {
        None
    } else {
        server.worker.abort();
        let _ = (&mut server.worker).await;
        let history = if history::same_source(&config, &server.config) {
            std::mem::take(&mut server.live.lock().unwrap().history)
        } else {
            server
                .archive
                .as_ref()
                .map(history::Archive::restore)
                .unwrap_or_default()
        };
        Some(history)
    };
    server.raw = raw;
    server.config = Arc::new(config);
    // A device can change roles in one save. Stop its old poller first.
    let monitor = &mut *server;
    Server::sync_observers(
        &mut monitor.observers,
        &monitor.config,
        monitor.archive.as_ref(),
        &monitor.secrets,
    )
    .await;
    if let Some(history) = restart {
        (server.live, server.worker) = Server::worker(
            &server.path,
            &server.secrets,
            &server.config,
            history,
            &server.hooks,
            &server.observers,
        );
    } else if backups_changed {
        server.live.lock().unwrap().set_backups(&server.observers);
    }
    // Return the actual decision, including any preserved pending countdown.
    let mut saved = server.document();
    saved.0["status"] = json!(server.status(false, None, None));
    Ok(saved)
}

async fn archive(
    State(app): State<Shared>,
    headers: HeaderMap,
    axum::extract::Query(page): axum::extract::Query<history::Page>,
) -> Result<impl IntoResponse, ApiError> {
    let server = app.lock().await;
    server.authorize(&headers)?;
    let archive = server.archive.clone();
    drop(server);
    let unavailable = || {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "History unavailable".into(),
        )
    };
    tokio::task::spawn_blocking(move || archive?.page(page).ok())
        .await
        .ok()
        .flatten()
        .map(|json| ([(header::CONTENT_TYPE, "application/json")], json))
        .ok_or_else(unavailable)
}

async fn headers(
    State(host): State<std::net::IpAddr>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let valid = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok()?.parse::<axum::http::uri::Authority>().ok())
        .is_some_and(|h| {
            let name = h.host().trim_matches(['[', ']']);
            (name.eq_ignore_ascii_case("localhost")
                && (host.is_loopback() || host.is_unspecified()))
                || name
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| host.is_unspecified() || ip == host)
        });
    if !valid {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'; base-uri 'none'"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

const I18N: &str = concat!(
    "const catalogs = {\"en-US\":{},\"de-DE\":",
    include_str!("../client/static/locales/de-DE.json"),
    ",\"es-ES\":",
    include_str!("../client/static/locales/es-ES.json"),
    ",\"fr-FR\":",
    include_str!("../client/static/locales/fr-FR.json"),
    "};\n",
    include_str!("../client/static/i18n.js"),
);

fn router(server: Shared, host: std::net::IpAddr) -> Router {
    macro_rules! asset {
        ($file:literal, $mime:literal) => {
            get(async || {
                (
                    [(header::CONTENT_TYPE, $mime)],
                    include_bytes!(concat!("../client/static/", $file)).as_slice(),
                )
            })
        };
    }

    Router::new()
        .route(
            "/",
            get(async || Html(include_str!("../client/static/index.html"))),
        )
        .route("/style.css", asset!("style.css", "text/css"))
        .route(
            "/i18next.min.js",
            asset!("i18next.min.js", "text/javascript"),
        )
        .route(
            "/i18next-LICENSE.txt",
            asset!("i18next-LICENSE.txt", "text/plain"),
        )
        .route(
            "/i18n.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    I18N,
                )
            }),
        )
        .route("/themes.js", asset!("themes.js", "text/javascript"))
        .route("/themes.css", asset!("themes.css", "text/css"))
        .route("/app.js", asset!("app.js", "text/javascript"))
        .route("/controls.js", asset!("controls.js", "text/javascript"))
        .route("/history.js", asset!("history.js", "text/javascript"))
        .route("/traversal.js", asset!("traversal.js", "text/javascript"))
        .route("/icon.svg", asset!("icon.svg", "image/svg+xml"))
        .route("/favicon.ico", asset!("favicon.ico", "image/x-icon"))
        .route("/icons.svg", asset!("icons.svg", "image/svg+xml"))
        .route("/figtree.woff2", asset!("figtree.woff2", "font/woff2"))
        .route(
            "/ibm-plex-sans.woff2",
            asset!("ibm-plex-sans.woff2", "font/woff2"),
        )
        .route("/OFL.txt", asset!("OFL.txt", "text/plain"))
        .route(
            "/ibm-plex-sans-OFL.txt",
            asset!("ibm-plex-sans-OFL.txt", "text/plain"),
        )
        .route(
            "/lucide-LICENSE.txt",
            asset!("lucide-LICENSE.txt", "text/plain"),
        )
        .route("/api/discover", axum::routing::put(discover))
        .route("/api/description", axum::routing::put(description))
        .route("/api/test-connection", axum::routing::put(test_connection))
        .route("/api/power", get(power))
        .route(
            "/jetbrains-mono.woff2",
            asset!("jetbrains-mono.woff2", "font/woff2"),
        )
        .route(
            "/jetbrains-mono-OFL.txt",
            asset!("jetbrains-mono-OFL.txt", "text/plain"),
        )
        .route("/api/logout", axum::routing::put(auth::logout))
        .route("/api/login", get(auth::passwordless).put(auth::login))
        .route("/api/password", axum::routing::put(auth::create))
        .route("/api/diagnostics", get(diagnostics::read))
        .route("/api/history", get(archive))
        .route("/api/update", axum::routing::put(updates::request))
        .route("/api/update/resume", axum::routing::put(updates::resume))
        .route("/api/countdown", axum::routing::put(countdown))
        .route("/api/status", get(status))
        .route("/api/hooks", axum::routing::put(hooks::edit))
        .route("/api/config", get(load).put(save))
        .layer(middleware::from_fn_with_state(host, headers))
        .with_state(server)
}

fn has_desktop() -> bool {
    #[cfg(all(windows, not(feature = "test-recorder")))]
    return desktop::available();
    #[cfg(not(all(windows, not(feature = "test-recorder"))))]
    false
}

fn run_until_exit(monitor: impl Future<Output = Result<()>>) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(monitor);
    // Dropping the TCP future cannot cancel a blocking system DNS lookup.
    // Give tasks time to finish, but keep Exit usable during a network outage.
    runtime.shutdown_timeout(std::time::Duration::from_millis(500));
    result
}

fn main() -> Result<()> {
    let args = Args::parse();
    #[cfg(all(windows, not(feature = "test-recorder")))]
    if let Some(mode) = &args.suspend_helper {
        return suspend::run(mode == "hibernate");
    }
    #[cfg(all(windows, not(feature = "test-recorder")))]
    if let Some(pid) = args.install_service {
        return desktop::run_installer(&args, pid);
    }
    #[cfg(windows)]
    if let Some(source) = &args.seed_service {
        let secrets = Secrets::load(source)?;
        let path = std::env::current_exe()?.with_file_name("config.yaml");
        ensure_config(&path)?;
        return auth::Auth::seed_service(&path, secrets.get("WNC_ADMIN_TOKEN"));
    }
    #[cfg(windows)]
    if let Some(staged) = &args.finish_update {
        let result = updates::finish(&args, staged);
        if let Err(e) = &result {
            let path = args.config.as_deref().unwrap_or(staged);
            log::update(
                path.parent().unwrap(),
                &format!("Update helper failed: {e}"),
            );
        }
        return result;
    }
    #[cfg(windows)]
    if args.service {
        return service::start();
    }
    #[cfg(all(windows, not(feature = "test-recorder")))]
    if !args.check && !args.reset_password && !args.edit_hooks && service::installed()? {
        if !args.no_window && desktop::interactive() {
            desktop::service_installed();
        }
        anyhow::bail!("WindowsNUTMonitor is installed. Use the service dashboard.");
    }
    run(args, std::future::pending())
}
fn run(args: Args, stop: impl Future<Output = ()>) -> Result<()> {
    let path = match &args.config {
        Some(path) => std::path::absolute(path)?,
        None => std::env::current_exe()?.with_file_name("config.yaml"),
    };
    let dir = path
        .parent()
        .context("Expected a configuration file path")?;
    if args.edit_hooks {
        return hooks::issue_code(&path);
    }
    if args.reset_password {
        return auth::reset(&path);
    }
    let result = run_until_exit(async {
        tokio::select! {
            result=serve(&args,&path,dir)=>result,
            _=stop=>Ok(())
        }
    });
    if !args.check && result.is_ok() {
        log::stopped(dir);
    }
    if result.is_err() && !args.check {
        // Parser diagnostics can contain configuration text. Keep them off disk.
        #[cfg(windows)]
        if args
            .ready_event
            .as_deref()
            .is_some_and(ready::Ready::is_candidate)
            && let Err(error) = &result
            && let Some(reason) = error.downcast_ref::<Preflight>()
        {
            log::update(dir, &format!("Update startup rejected: {reason}"));
        }
        log::startup_failure(dir);
        #[cfg(all(windows, not(feature = "test-recorder")))]
        if args.ready_event.is_none() && !args.no_window && !args.service && desktop::interactive()
        {
            desktop::startup_failure();
        }
    }
    result
}

fn ensure_config(path: &std::path::Path) -> Result<()> {
    if !path.try_exists()? {
        let mut raw = include_str!("../config.example.yaml").to_owned();
        // A missing YAML file alone isn't permission to prune an existing archive.
        if path
            .with_added_extension("sqlite3")
            .try_exists()
            .unwrap_or(true)
        {
            let mut config: Config = serde_saphyr::from_str(&raw)?;
            config.history_days = 0;
            raw = config::block_yaml(&config)?;
        }
        std::io::Write::write_all(&mut fs::File::create_new(path)?, raw.as_bytes())?;
        log::record(path.parent().unwrap(), "Created dry-run configuration");
    }
    Ok(())
}

#[test]
fn only_new_setups_start_with_ninety_days_of_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let retention = || {
        ensure_config(&path).unwrap();
        config::parse(&config::read(&path).unwrap(), &Secrets::test())
            .unwrap()
            .history_days
    };
    assert_eq!(retention(), 90);

    for (setting, expected) in [("", 0), ("history_days: 0", 0), ("history_days: 180", 180)] {
        let saved = format!("nut: {{host: localhost, ups: ups}}\nshutdown: {{}}\n{setting}");
        fs::write(&path, &saved).unwrap();
        assert_eq!(retention(), expected);
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    }

    fs::remove_file(&path).unwrap();
    fs::File::create(path.with_added_extension("sqlite3")).unwrap();
    assert_eq!(retention(), 0);
}

// Only these fixed messages are safe to show from the SYSTEM check.
// Raw configuration and protocol errors can include credentials.
#[derive(Debug)]
struct Preflight(&'static str);

impl std::fmt::Display for Preflight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

async fn serve(args: &Args, path: &std::path::Path, dir: &std::path::Path) -> Result<()> {
    // Reserve time for process startup and exit within the shipped helper's
    // 15 s desktop / 30 s service windows. Start counting before config load.
    #[cfg(windows)]
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_secs(if args.service { 25 } else { 12 });
    // The dashboard port no longer acts as an accidental single-instance guard.
    // Keep the lock separate because saves replace the YAML file atomically.
    let _lock = if args.check {
        None
    } else {
        let file = fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_added_extension("lock"))?;
        file.try_lock().context(Preflight(
            "Cannot lock configuration. Is another monitor running?",
        ))?;
        Some(file)
    };
    #[cfg(windows)]
    let installing = args.service
        && args
            .ready_event
            .as_deref()
            .is_some_and(|s| s.starts_with(service::INSTALL_EVENT));
    #[cfg(windows)]
    let candidate = args
        .ready_event
        .as_deref()
        .filter(|name| ready::Ready::is_candidate(name));
    #[cfg(windows)]
    let updating = candidate.is_some();
    #[cfg(not(windows))]
    let updating = false;
    // Only reject recoverable errors when a helper can restore monitoring.
    #[cfg(windows)]
    let strict = || args.check || candidate.is_some_and(|name| !ready::Ready::helper_gone(name));
    #[cfg(not(windows))]
    let strict = || args.check;
    #[cfg(windows)]
    if !args.check
        && candidate.is_some_and(|name| !name.starts_with(ready::CANDIDATE_EVENT))
        && let Err(error) = updates::protect_legacy_candidate(path)
    {
        if strict() {
            return Err(error.context(Preflight("Cannot save rollback marker")));
        }
        log::update(
            dir,
            "Cannot save recovery state. Back up wnc.previous.exe before restarting WNC.",
        );
    }
    if !args.check && !updating {
        ensure_config(path)?;
    }
    let raw = config::read(path).context(Preflight("Cannot read the configuration file"))?;
    let secrets = Arc::new(
        if strict() {
            Secrets::load(dir)
        } else {
            Secrets::for_monitor(path)
        }
        .context(Preflight(
            "Cannot load environment settings. Check .env and encrypted credentials on this PC.",
        ))?,
    );
    let mut config =
        config::parse(&raw, &secrets).context(Preflight("Invalid monitor configuration"))?;
    if let Err(error) = credentials::load(path, &mut config) {
        if strict() {
            return Err(error.context(Preflight(
                "Cannot read saved UPS passwords. Re-enter them in Devices.",
            )));
        }
        log::record(
            dir,
            "Some UPS passwords could not be loaded. Re-enter them in Devices.",
        );
    }
    #[cfg(all(windows, not(feature = "test-recorder")))]
    if hibernation_unavailable(config.shutdown.action, suspend::hibernate_available) {
        if args.check {
            eprintln!("Warning: {HIBERNATION_WARNING}");
        } else {
            log::record(dir, format_args!("Warning: {HIBERNATION_WARNING}"));
        }
    }
    if config
        .shutdown
        .reason
        .as_ref()
        .is_some_and(|r| !reasons::choices().contains_key(r))
    {
        if args.check {
            eprintln!("Unknown shutdown reason. Will use the Windows default.");
        } else {
            log::record(dir, "Unknown shutdown reason. Using Windows default.");
        }
        config.shutdown.reason = None;
    }
    let config = Arc::new(config);
    let mut host: std::net::IpAddr = match secrets.get("WNC_HOST") {
        "" => "127.0.0.1",
        ip => ip,
    }
    .parse()
    .context(Preflight("Invalid WNC_HOST"))?;
    let port = DashboardPort::new(args.port, secrets.get("WNC_PORT"))
        .context(Preflight("Invalid WNC_PORT"))?;
    let hooks = match hooks::Hooks::load(dir) {
        Ok(hooks) => hooks,
        Err(err) if strict() => return Err(err.context(Preflight("Cannot load hooks.yaml"))),
        Err(_) => {
            log::record(
                dir,
                "Invalid hooks.yaml. Monitoring continues without hooks.",
            );
            hooks::Hooks::default()
        }
    };
    let auth = if args.check {
        auth::Auth::check(path).context(Preflight(
            "Cannot read dashboard credentials. Check the source and database compatibility.",
        ))?
    } else {
        auth::Auth::load(path, secrets.get("WNC_ADMIN_TOKEN"), updating)
    };
    if auth.local_only() && !host.is_loopback() {
        if !args.check {
            log::record(
                dir,
                "Using loopback until a dashboard password is set. Restart to apply WNC_HOST.",
            );
        }
        host = std::net::Ipv4Addr::LOCALHOST.into();
    }
    if args.check {
        history::check(path).context(Preflight(
            "Cannot read history. Check the SQLite archive and WNC version.",
        ))?;
        // Manual installs can probe a strict port now. During an in-app
        // switch the original desktop still owns the listener.
        if args.service && !args.check_service && !matches!(port, DashboardPort::Preferred(_)) {
            TcpListener::bind((host, port.initial())).await
                .context(Preflight("Cannot bind the configured dashboard address. Check WNC_HOST or select another -Port."))?;
        }
        // Ordinary --check stays offline. Validate live monitoring with the
        // service account's settings before the desktop gives up control.
        if args.check_service && !config.shutdown.dry_run {
            let sample = monitor::read(&config.nut, &secrets)
                .await
                .map_err(anyhow::Error::msg)
                .context(Preflight(
                    "Cannot read the UPS as SYSTEM. Check the NUT connection and credentials.",
                ))?;
            anyhow::ensure!(
                sample.power == nut::Power::Online,
                Preflight("UPS is not on mains power.")
            );
            if config.nut.secondary {
                secondary::check(&config.nut, &secrets)
                    .await
                    .context(Preflight(
                        "NUT secondary registration failed. Check monitor permissions.",
                    ))?;
            }
        }
        if path.with_added_extension("auth.sqlite3").exists() {
            auth.warn_if_open();
        }
        println!("Configuration valid");
        return Ok(());
    }
    #[cfg(all(windows, not(feature = "test-recorder")))]
    desktop::set_keep_running(config.keep_running_on_close);
    let mut archive = history::Archive::open(path, &config)
        .map_err(|e| log::record(dir, format_args!("History unavailable: {e}")))
        .ok();
    // A blocked rollback may leave the rejected binary in place, even
    // across restarts. Keep monitoring without deleting history.
    let (restart, mut restarting) = tokio::sync::watch::channel(false);
    let mut updates = updates::State::new(restart, path, updating);
    #[cfg(windows)]
    let blocked = args
        .ready_event
        .as_deref()
        .is_some_and(|s| s.starts_with(ready::BLOCKED_EVENT));
    #[cfg(not(windows))]
    let blocked = false;
    updates.install_paused |= blocked;
    #[cfg(windows)]
    if let Some(event) = &args.ready_event
        && (updating || event.starts_with(ready::RESTORE_EVENT))
    {
        // Each candidate and restore has a unique event. Keep its name private.
        updates.update_id.push(':');
        updates.update_id.push_str(&config::digest(event));
    }
    #[cfg(windows)]
    if !updating && !updates.install_paused {
        config::migrate_env(dir);
    }
    if (updating || updates.install_paused)
        && let Some(archive) = &mut archive
    {
        archive.defer_retention();
    }
    let history = archive
        .as_ref()
        .map(history::Archive::restore)
        .unwrap_or_default();
    let mut observers = Vec::new();
    Server::sync_observers(&mut observers, &config, archive.as_ref(), &secrets).await;
    let (live, worker) = Server::worker(path, &secrets, &config, history, &hooks, &observers);
    let server = Server {
        path: path.to_owned(),
        raw,
        config,
        secrets,
        live,
        worker,
        observers,
        auth,
        archive,
        hooks,
        updates,
    };
    let server = Arc::new(AsyncMutex::new(server));
    #[cfg(windows)]
    if let Some(name) = args.ready_event.clone().filter(|_| !updating) {
        let monitor = server.clone();
        tokio::spawn(async move {
            for _ in 0..300 {
                let ready = {
                    let server = monitor.lock().await;
                    let live = server.live.lock().unwrap();
                    if installing {
                        !server.auth.locked() && live.service_ready(&server.config)
                    } else {
                        live.has_polled()
                    }
                };
                if ready && ready::Ready::signal(&name).is_ok() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        });
    }
    if !updating {
        updates::start(server.clone());
    }
    let app = router(server.clone(), host);
    let listening = async {
        tokio::select! {
            result=listen(host,port,dir,app,
                #[cfg(windows)]
                candidate.map(|name| (name, deadline)),
                async {
                #[cfg(windows)]
                if let Some(name) = candidate {
                    if let Err(error) = updates::confirm_startup(&server, name, deadline).await {
                        if !ready::Ready::helper_gone(name) {
                            return Err(error);
                        }
                        // Nobody is left to restore the old process. Keep polling,
                        // but leave retention suspended until manual verification.
                        log::record(dir, "Update helper disappeared. Monitoring continues. Verify the installation and follow the rollback marker steps in OPERATIONS.md.");
                        let mut state = server.lock().await;
                        state.updates.busy = false;
                        state.updates.install_paused = true;
                        // Never reseed or downgrade credentials after binding the listener.
                        if state.auth.publish_pending(path).is_err() {
                            log::record(dir, "Dashboard locked. Restart WNC to retry credential storage.");
                        }
                    }
                    updates::start(server.clone());
                }
                Ok(())
            })=>result,
            _=restarting.changed()=>Ok(())
        }
    };
    log::record(dir, "Monitoring started");
    #[cfg(all(windows, not(feature = "test-recorder")))]
    if !args.no_window && !args.service && desktop::interactive() {
        let exit = desktop::launch(dir, &server, port);
        tokio::select! {
            Ok(()) = exit => return Ok(()),
            result = listening => return result,
        }
    }
    listening.await
}

// A fallback chosen for this launch must never become a service setting.
#[derive(Clone, Copy)]
enum DashboardPort {
    Default,
    Fixed(u16),
    Preferred(u16),
}

impl DashboardPort {
    fn initial(self) -> u16 {
        match self {
            Self::Default => 8080,
            Self::Fixed(n) | Self::Preferred(n) => n,
        }
    }

    fn new(explicit: Option<u16>, configured: &str) -> Result<Self> {
        Ok(match explicit {
            Some(port) => Self::Fixed(port),
            None if configured.is_empty() => Self::Default,
            None => Self::Preferred(configured.parse().context("Invalid WNC_PORT")?),
        })
    }

    #[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
    fn installer_args(self) -> String {
        match self {
            Self::Default => String::new(),
            Self::Fixed(port) => format!("--port {port}"),
            Self::Preferred(port) => format!("--preferred-port {port}"),
        }
    }
}

#[test]
fn service_preserves_port_policy() {
    for (explicit, configured, expected) in [
        (None, "", ""),
        (None, "8081", "--preferred-port 8081"),
        (None, "0", "--preferred-port 0"),
        (Some(0), "8081", "--port 0"),
        (Some(8082), "invalid", "--port 8082"),
    ] {
        assert_eq!(
            DashboardPort::new(explicit, configured)
                .unwrap()
                .installer_args(),
            expected
        );
    }
}

async fn listen(
    host: std::net::IpAddr,
    requested: DashboardPort,
    dir: &std::path::Path,
    app: Router,
    #[cfg(windows)] candidate: Option<(&str, std::time::Instant)>,
    on_bound: impl Future<Output = Result<()>>,
) -> Result<()> {
    let mut port = requested.initial();
    let mut reported = false;
    let listener = loop {
        match TcpListener::bind((host, port)).await {
            Ok(listener) => break listener,
            Err(err)
                if matches!(requested, DashboardPort::Preferred(_))
                    && port != 0
                    && matches!(
                        err.kind(),
                        std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                    ) =>
            {
                log::record(
                    dir,
                    format_args!("Port {port} occupied. Selecting a free port."),
                );
                port = 0;
            }
            Err(err) => {
                if !reported {
                    log::record(
                        dir,
                        format_args!("Dashboard unavailable on port {}: {err}. Retrying.", port),
                    );
                    reported = true;
                }
                let retry = std::time::Duration::from_secs(3);
                #[cfg(windows)]
                if let Some((name, deadline)) = candidate
                    && !ready::Ready::helper_gone(name)
                {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    anyhow::ensure!(
                        !remaining.is_zero(),
                        Preflight("Cannot bind dashboard port")
                    );
                    tokio::time::sleep(retry.min(remaining)).await;
                    continue;
                }
                tokio::time::sleep(retry).await;
            }
        }
    };
    on_bound.await?;
    log::record(
        dir,
        format_args!("Dashboard listening on http://{}/", listener.local_addr()?),
    );
    #[cfg(all(windows, not(feature = "test-recorder")))]
    desktop::dashboard_ready(listener.local_addr()?);
    // Passing the router itself would copy every route for each connection.
    axum::serve(listener, app.into_make_service()).await?;
    Ok(())
}

#[test]
fn exit_does_not_wait_for_a_stalled_resolver() {
    let (release, blocked) = std::sync::mpsc::channel();
    let (started, ready) = tokio::sync::oneshot::channel();
    run_until_exit(async move {
        tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = blocked.recv_timeout(std::time::Duration::from_secs(5));
        });
        ready.await?;
        Ok(())
    })
    .unwrap();
    // If teardown waited for the entire timeout the receiver is already gone.
    release.send(()).expect("Exit waited for the resolver");
}
