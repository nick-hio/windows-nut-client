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
};

// Read only the end of this monitor's own log, even if rotation failed.
fn tail(dir: &Path, secrets: &Secrets, config: &Config) -> std::io::Result<Vec<String>> {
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
    let passwords = std::iter::once(secrets.get("NUT_PASSWORD"))
        .chain(config.devices().filter_map(|n| n.password.as_deref()))
        .collect::<Vec<_>>();
    let escaped = passwords.iter().map(|p| nut::escape(p)).collect::<Vec<_>>();
    let credentials = passwords
        .into_iter()
        .chain(escaped.iter().map(String::as_str))
        .chain([secrets.get("WNC_ADMIN_TOKEN")])
        .collect::<Vec<_>>();
    Ok(lines
        .rev()
        .take(250)
        .map(|line| {
            mask(
                line,
                credentials.iter().copied(),
                secrets.get("NUT_USERNAME"),
            )
        })
        .collect())
}

// Match on the original text so one replacement cannot expose part of
// another credential. Hide the whole field rather than pinpointing a short
// password in a recognizable word or timestamp.
fn mask<'a>(line: &str, credentials: impl IntoIterator<Item = &'a str>, user: &str) -> String {
    let mut hidden = vec![false; line.len()];
    for secret in credentials.into_iter().filter(|s| !s.is_empty()) {
        // A repeated multiword password can overlap itself across fields.
        // Avoid exposing a suffix or doing an unbounded search per character.
        if secret.contains(char::is_whitespace) && line.contains(secret) {
            return "•••".into();
        }
        for (start, _) in line.match_indices(secret) {
            hidden[start..start + secret.len()].fill(true);
        }
    }
    let mut start = 0;
    for field in line.split_inclusive(char::is_whitespace) {
        let end = start + field.trim_end().len();
        if hidden[start..end].contains(&true) {
            hidden[start..end].fill(true);
        }
        start += field.len();
    }
    // A user named "monitor" must not obscure "monitoring".
    if !user.is_empty() {
        for (start, _) in line.match_indices(user) {
            let end = start + user.len();
            if !line[..start].ends_with(char::is_alphanumeric)
                && !line[end..].starts_with(char::is_alphanumeric)
            {
                hidden[start..end].fill(true);
            }
        }
    }
    let mut out = String::new();
    for (i, c) in line.char_indices() {
        if !hidden[i] {
            out.push(c);
        } else if i == 0 || !hidden[i - 1] {
            out.push_str("•••");
        }
    }
    out
}

#[test]
fn mask_entire_fields_including_escaped_and_overlapping_secrets() {
    assert_eq!(
        mask("2026-12-24T15:45:00Z UPS offline", ["2026", "", ""], ""),
        "••• UPS offline"
    );
    assert_eq!(
        mask("read abcDEFghi! done", ["abcDEF", "DEFghi", ""], ""),
        "read ••• done"
    );
    assert_eq!(mask("abc abc abc", ["abc abc", "", ""], ""), "•••");
    let password = r#"é"c\d"#;
    let escaped = nut::escape(password);
    assert_eq!(
        mask(
            &format!("({password}) {escaped} (Jane Doe)"),
            [password, &escaped, ""],
            "Jane Doe"
        ),
        "••• ••• (•••)"
    );
}

// Build the export from typed values only. Never include arbitrary NUT strings,
// configuration, identifiers, server banners, paths, log text or error bodies.
fn report(config: &Config, live: &Live) -> Value {
    let sample = live.telemetry(config).cloned().unwrap_or_default();
    json!({
        "version":crate::updates::CURRENT,
        "generated_at":nut::timestamp(),
        "power":sample.power, "battery_percent":sample.battery_percent,
        "runtime_seconds":sample.runtime_seconds, "load_percent":sample.load_percent,
        "variable_count":sample.variables.len(), "variables_truncated":sample.truncated,
        "poll_seconds":live.poll_interval(config), "secondary":config.nut.secondary,
        "registered":live.registration==crate::secondary::REGISTERED,
        "dry_run":config.shutdown.dry_run, "ordinary_action":config.shutdown.action,
        "decision":live.decision(config), "read_error":sample.power == nut::Power::Unknown && live.read_error(config).is_some(),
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
    let logged = config.clone();
    let logs = tokio::task::spawn_blocking(move || tail(&dir, &read_secrets, &logged));
    let versions = nut::versions(&config.nut, &secrets).await.ok();
    let lines = logs.await.ok().and_then(Result::ok);
    let server = app.lock().await;
    // Rank changes do not affect the connection or the secrets used to mask logs.
    if server.config.additional.len() != config.additional.len()
        || !server
            .config
            .devices()
            .zip(config.devices())
            .all(|(now, old)| now.same_poll(old))
    {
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
            "{}\nmonitor {} {} private monitoring (monitor)\n",
            "line\n".repeat(300),
            secrets.get("NUT_PASSWORD"),
            secrets.get("WNC_ADMIN_TOKEN")
        ),
    )
    .unwrap();
    let mut config =
        crate::config::parse(include_str!("../config.example.yaml"), &secrets).unwrap();
    config.nut.password = Some("private".into());
    let lines = tail(dir.path(), &secrets, &config).unwrap();
    assert_eq!(lines.len(), 250);
    assert_eq!(lines[0], "••• ••• ••• ••• monitoring (•••)");

    let mut live = Live::default();
    live.error = Some("sensitive message".into());
    live.registration = "sensitive login".into();
    let data = report(&config, &live).to_string();
    assert!(!data.contains("sensitive") && !data.contains(&config.nut.host));
    live.registration = crate::secondary::REGISTERED.into();
    assert_eq!(report(&config, &live)["registered"], true);
}
