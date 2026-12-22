mod config;
#[cfg(all(windows, not(feature = "test-recorder")))]
mod desktop;
mod history;
mod log;
mod monitor;
mod nut;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use clap::Parser;
use config::{Config, Secrets};
use monitor::Live;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::Mutex as AsyncMutex, task::JoinHandle};

#[derive(Parser)]
#[command(about = "Monitor a UPS and serve the Windows NUT Client dashboard on loopback")]
struct Args {
    /// YAML file (default: config.yaml beside this executable)
    #[arg(long)]
    config: Option<PathBuf>,
    /// Dashboard and read-only power API port
    #[arg(long, default_value_t = 8080)]
    port: u16,
    /// Keep the monitor attached to the terminal without a desktop window or tray
    #[arg(long)]
    no_window: bool,
    /// Validate settings and exit without monitoring or requesting shutdown
    #[arg(long)]
    check: bool,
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
}

impl Server {
    fn start(
        path: PathBuf,
        secrets: Arc<Secrets>,
        raw: String,
        config: Config,
        history: history::History,
    ) -> Self {
        let config = Arc::new(config);
        let live = Arc::new(Mutex::new(Live::with_history(history)));
        let worker = tokio::spawn(monitor::run(
            config.clone(),
            secrets.clone(),
            path.parent().unwrap().to_owned(),
            live.clone(),
        ));
        Self {
            path,
            secrets,
            raw,
            config,
            live,
            worker,
        }
    }

    fn authorize(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let expected = format!("Bearer {}", self.secrets.get("WNC_ADMIN_TOKEN"));
        if headers
            .get(header::AUTHORIZATION)
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(expected.as_bytes())))
        {
            Ok(())
        } else {
            Err((StatusCode::UNAUTHORIZED, "Invalid token".into()))
        }
    }

    fn revision(&self) -> String {
        Sha256::digest(self.raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn status(&self) -> Value {
        let live = self.live.lock().unwrap();
        let sample = live.current(&self.config);
        let decision = live.decision(&self.config);
        let history = live.history.snapshot();
        let error = live.error.clone();
        let shutdown_error = live.shutdown_error.clone();
        drop(live);
        let nut = &self.config.nut;
        json!({
            "state":sample, "nut_error":error, "history":history, "rules":self.config.shutdown, "host":nut.host, "ups":nut.ups,
            "dry_run":self.config.shutdown.dry_run, "force":self.config.shutdown.force,
            "action":decision.action, "generated_at_ms":chrono::Utc::now().timestamp_millis(),
            "remaining_seconds":decision.remaining_seconds,"shutdown_error":shutdown_error
        })
    }

    fn document(&self) -> Json<Value> {
        Json(json!({
            "yaml": self.raw, "config": *self.config, "revision": self.revision(),
            "desktop": has_desktop()
        }))
    }
}

type Shared = Arc<AsyncMutex<Server>>;
type ApiError = (StatusCode, String);
type Reply = Result<Json<Value>, ApiError>;

async fn power(State(app): State<Shared>) -> Result<Json<nut::Sample>, StatusCode> {
    let server = app.lock().await;
    if !server.config.power_api_enabled {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(server.live.lock().unwrap().current(&server.config)))
}

async fn status(State(app): State<Shared>, headers: HeaderMap) -> Reply {
    let server = app.lock().await;
    server.authorize(&headers)?;
    Ok(Json(server.status()))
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
}

impl Edit {
    fn parse(&self, secrets: &Secrets) -> Result<(String, Config), ApiError> {
        let invalid = |msg| (StatusCode::UNPROCESSABLE_ENTITY, msg);
        let raw = match (&self.yaml, &self.config) {
            (Some(raw), _) => config::normalize(raw),
            (_, Some(config)) => {
                serde_saphyr::to_string(config).map_err(|e| invalid(e.to_string()))?
            }
            _ => return Err(invalid("Provide a configuration".into())),
        };
        let config = config::parse(&raw, secrets).map_err(|e| invalid(e.to_string()))?;
        Ok((raw, config))
    }
}

async fn test_connection(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(edit): Json<Edit>,
) -> Reply {
    let secrets = {
        let server = app.lock().await;
        server.authorize(&headers)?;
        server.secrets.clone()
    };
    let (_, config) = edit.parse(&secrets)?;
    monitor::read(&config, &secrets)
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

async fn apply_edit(app: Shared, headers: HeaderMap, edit: Edit) -> Reply {
    let mut server = app.lock().await;
    server.authorize(&headers)?;
    let (raw, config) = edit.parse(&server.secrets)?;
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
    config::write(&server.path, &raw).map_err(io_error)?;
    #[cfg(all(windows, not(feature = "test-recorder")))]
    desktop::set_keep_running(config.keep_running_on_close);
    // Desktop and API preferences must not interrupt a shutdown countdown.
    if config.nut == server.config.nut
        && config.poll_seconds == server.config.poll_seconds
        && config.shutdown == server.config.shutdown
    {
        server.raw = raw;
        server.config = Arc::new(config);
    } else {
        server.worker.abort();
        let _ = (&mut server.worker).await;
        let history = if config.nut == server.config.nut {
            std::mem::take(&mut server.live.lock().unwrap().history)
        } else {
            Default::default()
        };
        *server = Server::start(
            server.path.clone(),
            server.secrets.clone(),
            raw,
            config,
            history,
        );
    }
    // Return the actual decision, including any preserved pending countdown.
    let mut saved = server.document();
    saved.0["status"] = server.status();
    Ok(saved)
}

async fn headers(req: axum::extract::Request, next: Next) -> Response {
    // Only the loopback dashboard and local clients should be able to
    // address this listener, even if a different name resolves to loopback.
    let local = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|value| {
            let host = match value.split_once(':') {
                Some((name, port)) if port.parse::<u16>().is_ok() => name,
                Some(_) => return false,
                None => value,
            };
            host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")
        });
    if !local {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'"
            .parse()
            .unwrap(),
    );
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response
}

fn router(server: Server) -> Router {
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
        .route("/app.js", asset!("app.js", "text/javascript"))
        .route("/history.js", asset!("history.js", "text/javascript"))
        .route("/icon.svg", asset!("icon.svg", "image/svg+xml"))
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
        .route("/api/test-connection", axum::routing::put(test_connection))
        .route("/api/power", get(power))
        .route("/api/status", get(status))
        .route("/api/config", get(load).put(save))
        .layer(middleware::from_fn(headers))
        .with_state(Arc::new(AsyncMutex::new(server)))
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
    let path = match &args.config {
        Some(path) => std::path::absolute(path)?,
        None => std::env::current_exe()?.with_file_name("config.yaml"),
    };
    let dir = path
        .parent()
        .context("Expected a configuration file path")?;
    let result = run_until_exit(serve(&args, &path, dir));
    if !args.check && result.is_ok() {
        log::stopped(dir);
    }
    if result.is_err() && !args.check {
        // Parser diagnostics can contain configuration text. Keep them off disk.
        log::startup_failure(dir);
        #[cfg(all(windows, not(feature = "test-recorder")))]
        if !args.no_window && desktop::interactive() {
            desktop::startup_failure();
        }
    }
    result
}

async fn serve(args: &Args, path: &std::path::Path, dir: &std::path::Path) -> Result<()> {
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
        file.try_lock()
            .context("Cannot lock configuration. Is another monitor running?")?;
        Some(file)
    };
    if !args.check && !path.try_exists()? {
        fs::File::create_new(path).and_then(|mut f| {
            std::io::Write::write_all(&mut f, include_bytes!("../config.example.yaml"))
        })?;
        log::record(dir, "Created dry-run configuration");
    }
    let raw = config::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let secrets = Arc::new(Secrets::load(dir, !args.check)?);
    let config = config::parse(&raw, &secrets)?;
    if args.check {
        println!("Configuration valid");
        return Ok(());
    }
    #[cfg(all(windows, not(feature = "test-recorder")))]
    desktop::set_keep_running(config.keep_running_on_close);
    let app = router(Server::start(
        path.to_owned(),
        secrets,
        raw,
        config,
        Default::default(),
    ));
    log::record(dir, "Monitoring started");
    #[cfg(all(windows, not(feature = "test-recorder")))]
    if !args.no_window && desktop::interactive() {
        let exit = desktop::launch(dir);
        tokio::select! {
            Ok(()) = exit => return Ok(()),
            result = listen(args, dir, app) => return result,
        }
    }
    listen(args, dir, app).await
}

async fn listen(args: &Args, dir: &std::path::Path, app: Router) -> Result<()> {
    let mut reported = false;
    let listener = loop {
        match TcpListener::bind(("127.0.0.1", args.port)).await {
            Ok(listener) => break listener,
            Err(err) => {
                if !reported {
                    log::record(
                        dir,
                        format_args!(
                            "Dashboard unavailable on port {}: {err}. Retrying.",
                            args.port
                        ),
                    );
                    reported = true;
                }
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
        }
    };
    log::record(
        dir,
        format_args!("Dashboard listening on http://{}/", listener.local_addr()?),
    );
    #[cfg(all(windows, not(feature = "test-recorder")))]
    desktop::dashboard_ready(listener.local_addr()?.port());
    axum::serve(listener, app).await?;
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
