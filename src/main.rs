mod config;
mod log;
mod monitor;
mod nut;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, Response},
    routing::get,
};
use clap::Parser;
use config::{Config, Method, Secrets};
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
    /// Validate settings and exit without monitoring or requesting shutdown
    #[arg(long)]
    check: bool,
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
    fn start(path: PathBuf, secrets: Arc<Secrets>, raw: String, config: Config) -> Self {
        let config = Arc::new(config);
        let live = Arc::new(Mutex::new(Live::default()));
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

    fn authorize(&self, headers: &HeaderMap, key: &str) -> Result<(), ApiError> {
        let expected = format!("Bearer {}", self.secrets.get(key));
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

    fn document(&self) -> Json<Value> {
        Json(json!({"yaml":self.raw,"config":*self.config,"revision":self.revision()}))
    }
}

type Shared = Arc<AsyncMutex<Server>>;
type ApiError = (StatusCode, String);
type Reply = Result<Json<Value>, ApiError>;

async fn power(State(app): State<Shared>) -> Json<nut::Sample> {
    let server = app.lock().await;
    Json(server.live.lock().unwrap().current(&server.config))
}

async fn poll(State(app): State<Shared>, Path(name): Path<String>, headers: HeaderMap) -> Reply {
    let server = app.lock().await;
    if !server
        .config
        .machines
        .get(&name)
        .is_some_and(|m| m.method == Method::PowerShell)
    {
        return Err((StatusCode::NOT_FOUND, "Unknown agent".into()));
    }
    server.authorize(&headers, &config::agent_key(&name))?;
    let mut live = server.live.lock().unwrap();
    live.seen.insert(name.clone(), nut::timestamp());
    let sample = live.current(&server.config);
    let mut reply = json!(sample);
    let decision = live.decision(&name, &sample);
    reply["action"] = json!(decision.action);
    reply["remaining_seconds"] = json!(decision.remaining_seconds);
    Ok(Json(reply))
}

async fn status(State(app): State<Shared>, headers: HeaderMap) -> Reply {
    let server = app.lock().await;
    server.authorize(&headers, "WNC_ADMIN_TOKEN")?;
    let live = server.live.lock().unwrap();
    let sample = live.current(&server.config);
    let mut machines = json!({});
    for (name, m) in &server.config.machines {
        let decision = live.decision(name, &sample);
        machines[name] = json!({"method":m.method,"dry_run":m.dry_run,"last_seen":live.seen.get(name),
            "action":decision.action,"remaining_seconds":decision.remaining_seconds});
    }
    let nut = &server.config.nut;
    Ok(Json(
        json!({"state":sample,"nut_error":live.error,"machines":machines,"host":nut.host,"ups":nut.ups}),
    ))
}

async fn load(State(app): State<Shared>, headers: HeaderMap) -> Reply {
    let server = app.lock().await;
    server.authorize(&headers, "WNC_ADMIN_TOKEN")?;
    Ok(server.document())
}

#[derive(Deserialize)]
struct Edit {
    revision: String,
    yaml: Option<String>,
    config: Option<Config>,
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
    server.authorize(&headers, "WNC_ADMIN_TOKEN")?;
    let invalid = |msg| (StatusCode::UNPROCESSABLE_ENTITY, msg);
    let raw = match (edit.yaml, edit.config) {
        (Some(raw), _) => config::normalize(&raw),
        (_, Some(config)) => {
            serde_saphyr::to_string(&config).map_err(|e| invalid(e.to_string()))?
        }
        _ => return Err(invalid("Provide a configuration".into())),
    };
    let config = config::parse(&raw, &server.secrets).map_err(|e| invalid(e.to_string()))?;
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
    config::write(&server.path.with_extension("yaml.bak"), &server.raw).map_err(io_error)?;
    config::write(&server.path, &raw).map_err(io_error)?;
    server.worker.abort();
    let _ = (&mut server.worker).await;
    *server = Server::start(server.path.clone(), server.secrets.clone(), raw, config);
    Ok(server.document())
}

async fn headers(req: axum::extract::Request, next: Next) -> Response {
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
    Router::new()
        .route(
            "/",
            get(async || Html(include_str!("../client/static/index.html"))),
        )
        .route(
            "/style.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../client/static/style.css"),
                )
            }),
        )
        .route(
            "/app.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../client/static/app.js"),
                )
            }),
        )
        .route(
            "/icon.svg",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("../client/static/icon.svg"),
                )
            }),
        )
        .route("/api/power", get(power))
        .route("/api/status", get(status))
        .route("/api/config", get(load).put(save))
        .route("/api/agent/{name}", get(poll))
        .layer(middleware::from_fn(headers))
        .with_state(Arc::new(AsyncMutex::new(server)))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let path = match &args.config {
        Some(path) => std::path::absolute(path)?,
        None => std::env::current_exe()?.with_file_name("config.yaml"),
    };
    let dir = path
        .parent()
        .context("Expected a configuration file path")?;
    let result = serve(&args, &path, dir).await;
    if result.is_err() && !args.check {
        // Parser diagnostics can contain configuration text. Keep them off disk.
        log::record(
            dir,
            "Monitor failed. Check configuration, credentials and directory access.",
        );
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
        println!("Created dry-run configuration in {}", path.display());
    }
    let raw = config::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let secrets = Arc::new(Secrets::load(dir, !args.check)?);
    let config = config::parse(&raw, &secrets)?;
    if args.check {
        println!("Configuration valid");
        return Ok(());
    }
    let app = router(Server::start(path.to_owned(), secrets, raw, config));
    log::record(dir, "Monitoring started");
    let mut reported = false;
    let listener = loop {
        match TcpListener::bind(("127.0.0.1", args.port)).await {
            Ok(listener) => break listener,
            Err(err) => {
                if !reported {
                    log::record(
                        dir,
                        format_args!(
                            "Dashboard and agents unavailable on port {}: {err}. Retrying.",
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
    axum::serve(listener, app).await?;
    Ok(())
}
