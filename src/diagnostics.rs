use crate::{
    Reply, Shared,
    config::{Config, Secrets},
    monitor::Live,
    nut,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

// Read only the end of this monitor's own log, even if rotation failed.
fn tail(dir: &Path, secrets: &Secrets) -> std::io::Result<Vec<String>> {
    let mut file = File::open(dir.join("monitor.log"))?;
    const LIMIT: u64 = 64 * 1024;
    let offset = file.metadata()?.len().saturating_sub(LIMIT);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(LIMIT).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    if offset > 0 {
        lines.next();
    }
    Ok(lines
        .rev()
        .take(250)
        .map(|line| {
            let mut safe = line.to_owned();
            for key in ["WNC_ADMIN_TOKEN", "NUT_PASSWORD"] {
                let value = secrets.get(key);
                if !value.is_empty() {
                    safe = safe.replace(value, "•••");
                }
            }
            let user = secrets.get("NUT_USERNAME");
            if user.is_empty() || !safe.contains(user) {
                return safe;
            }
            // Match whole names, including names with spaces. A user named
            // "monitor" must not obscure words such as "monitoring".
            let mut out = String::new();
            let mut from = 0;
            for (start, _) in safe.match_indices(user) {
                let end = start + user.len();
                if !safe[..start].ends_with(char::is_alphanumeric)
                    && !safe[end..].starts_with(char::is_alphanumeric)
                {
                    out.push_str(&safe[from..start]);
                    out.push_str("•••");
                    from = end;
                }
            }
            out.push_str(&safe[from..]);
            out
        })
        .collect())
}

// Build the export from typed values only. Never include arbitrary NUT strings,
// configuration, identifiers, server banners, paths, log text or error bodies.
fn report(config: &Config, live: &Live) -> Value {
    let sample = live.current(config);
    json!({
        "version":crate::updates::CURRENT,
        "generated_at":nut::timestamp(),
        "power":sample.power, "battery_percent":sample.battery_percent,
        "runtime_seconds":sample.runtime_seconds, "load_percent":sample.load_percent,
        "variable_count":sample.variables.len(), "variables_truncated":sample.truncated,
        "poll_seconds":config.poll_seconds, "secondary":config.nut.secondary,
        "registered":live.registration==crate::secondary::REGISTERED,
        "dry_run":config.shutdown.dry_run, "ordinary_action":config.shutdown.action,
        "decision":live.decision(config), "read_error":live.error.is_some(),
        "action_error":live.shutdown_error.is_some(),
    })
}

pub async fn read(State(app): State<Shared>, headers: HeaderMap) -> Reply {
    let server = app.lock().await;
    server.authorize(&headers)?;
    let config = server.config.clone();
    let secrets = server.secrets.clone();
    let dir = server.path.parent().unwrap().to_owned();
    drop(server);
    let read_secrets = secrets.clone();
    let logs = tokio::task::spawn_blocking(move || tail(&dir, &read_secrets));
    let versions =
        tokio::time::timeout(Duration::from_secs(4), nut::versions(&config.nut, &secrets))
            .await
            .ok()
            .and_then(Result::ok);
    let lines = logs.await.ok().and_then(Result::ok);
    let server = app.lock().await;
    if server.config.nut != config.nut {
        return Err((
            StatusCode::CONFLICT,
            "Connection changed. Refresh diagnostics.".into(),
        ));
    }
    let summary = report(&server.config, &server.live.lock().unwrap());
    Ok(Json(
        json!({"versions":versions,"lines":lines,"report":summary}),
    ))
}

#[test]
fn bounded_log_and_allowlisted_report() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Secrets::test();
    std::fs::write(
        dir.path().join("monitor.log"),
        format!(
            "{}\nmonitor {} {} monitoring (monitor)\n",
            "line\n".repeat(300),
            secrets.get("NUT_PASSWORD"),
            secrets.get("WNC_ADMIN_TOKEN")
        ),
    )
    .unwrap();
    let lines = tail(dir.path(), &secrets).unwrap();
    assert_eq!(lines.len(), 250);
    assert_eq!(lines[0], "••• ••• ••• monitoring (•••)");
    let config = crate::config::parse(include_str!("../config.example.yaml"), &secrets).unwrap();
    let mut live = Live::default();
    live.error = Some("sensitive message".into());
    live.registration = "sensitive login".into();
    let data = report(&config, &live).to_string();
    assert!(!data.contains("sensitive") && !data.contains(&config.nut.host));
    live.registration = crate::secondary::REGISTERED.into();
    assert_eq!(report(&config, &live)["registered"], true);
}
