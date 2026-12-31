use crate::config::{Nut, Secrets};
use anyhow::{Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use std::{borrow::Cow, collections::BTreeMap, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};

pub fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[derive(Default, Debug, Copy, Clone, PartialEq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Power {
    #[default]
    Unknown,
    Online,
    Calibrating,
    OnBattery,
    LowBattery,
    ForcedShutdown,
}

#[derive(Default, Serialize, Clone)]
pub struct Sample {
    pub power: Power,
    pub status: Option<String>,
    pub sampled_at: Option<String>,
    pub battery_percent: Option<f64>,
    pub runtime_seconds: Option<f64>,
    pub load_percent: Option<f64>,
    // Private telemetry. Never serialize identifiers into the public power API.
    #[serde(skip)]
    pub variables: Arc<BTreeMap<String, String>>,
    #[serde(skip)]
    pub truncated: bool,
}

impl Sample {
    pub fn mains_restored(&self) -> bool {
        // Keep CAL visible in telemetry even when the UPS confirms mains.
        self.power == Power::Online
            || (self.power == Power::Calibrating
                && self.status.as_deref().is_some_and(|status| {
                    let mut flags = status.split_ascii_whitespace();
                    flags.clone().any(|f| f == "OL") && !flags.any(|f| f == "OB")
                }))
    }
}

fn power(status: &str) -> Power {
    let has = |flag| status.split_ascii_whitespace().any(|v| v == flag);
    match (has("FSD"), has("OL"), has("OB"), has("LB")) {
        (true, ..) => Power::ForcedShutdown,
        _ if has("CAL") => Power::Calibrating,
        (_, true, false, _) => Power::Online,
        (_, false, true, true) => Power::LowBattery,
        (_, false, true, false) => Power::OnBattery,
        _ => Power::Unknown,
    }
}

async fn line(reader: &mut BufReader<TcpStream>) -> Result<String> {
    let mut bytes = Vec::new();
    Ok(line_into(reader, &mut bytes).await?.trim_end().to_owned())
}

// Reuse one buffer for a long list. The caller trims the line end.
async fn line_into<'a>(
    reader: &mut BufReader<TcpStream>,
    bytes: &'a mut Vec<u8>,
) -> Result<Cow<'a, str>> {
    bytes.clear();
    reader.take(65536).read_until(b'\n', bytes).await?;
    ensure!(bytes.last() == Some(&b'\n'), "Incomplete NUT response");
    Ok(String::from_utf8_lossy(bytes))
}

fn unquote(raw: &str) -> Result<String> {
    let mut value = String::with_capacity(raw.len().saturating_sub(2));
    let mut chars = raw.chars();
    ensure!(chars.next() == Some('"'), "Missing NUT quote");
    while let Some(c) = chars.next() {
        match c {
            '"' if chars.as_str().is_empty() => return Ok(value),
            '"' => bail!("Extra NUT fields"),
            '\\' => {
                if let Some(c) = chars.next() {
                    value.push(c);
                }
            }
            _ => value.push(c),
        }
    }
    bail!("Unclosed NUT quote")
}

pub(super) fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

pub(super) async fn connect(nut: &Nut, secrets: &Secrets) -> Result<BufReader<TcpStream>> {
    let endpoint = (nut.host.as_str(), nut.port);
    // The simulator can display arbitrary addresses. Never dial them, even
    // for discovery, login or a connection test from the settings editor.
    #[cfg(feature = "test-recorder")]
    let endpoint = match std::env::var_os("WNC_SIMULATOR_PORT") {
        Some(port) => ("127.0.0.1", port.to_string_lossy().parse::<u16>()?),
        None => endpoint,
    };
    let mut socket = BufReader::new(TcpStream::connect(endpoint).await?);
    if nut.authenticate {
        let (user, password) = match (&nut.username, &nut.password) {
            (Some(user), Some(password)) => (user.as_str(), password.as_str()),
            (None, None) if nut.credential.is_none() => {
                (secrets.get("NUT_USERNAME"), secrets.get("NUT_PASSWORD"))
            }
            _ => bail!("Missing NUT credentials"),
        };
        for (field, value) in [("USERNAME", user), ("PASSWORD", password)] {
            let value = escape(value);
            socket
                .get_mut()
                .write_all(format!("{field} \"{value}\"\n").as_bytes())
                .await?;
            ensure!(
                line(&mut socket).await? == "OK",
                "NUT authentication failed. Check credentials and the server allowlist."
            );
        }
    }
    Ok(socket)
}

pub(super) async fn exchange(socket: &mut BufReader<TcpStream>, command: &str) -> Result<String> {
    socket
        .get_mut()
        .write_all(format!("{command}\n").as_bytes())
        .await?;
    line(socket).await
}

pub(super) async fn query(socket: &mut BufReader<TcpStream>, command: &str) -> Result<String> {
    let reply = exchange(socket, command).await?;
    // Use known codes for diagnostics. Never echo optional server details.
    let code = reply
        .strip_prefix("ERR ")
        .and_then(|s| s.split_ascii_whitespace().next());
    match code {
        Some("ALREADY-LOGGED-IN") if command.starts_with("LOGIN ") => {
            bail!(
                "Secondary login refused (ALREADY-LOGGED-IN). The server reports this connection is already logged in."
            )
        }
        Some("ACCESS-DENIED") if command.starts_with("LOGIN ") => {
            bail!("Secondary login refused. Check credentials and upsmon secondary permissions.")
        }
        Some("ACCESS-DENIED") => {
            bail!("NUT access denied. Check credentials, permissions and the NAS allowlist.")
        }
        Some("UNKNOWN-UPS") => bail!("Unknown UPS name. Use Discover to check the server."),
        Some("DATA-STALE") => bail!("NUT data is stale"),
        Some("DRIVER-NOT-CONNECTED") => bail!("NUT driver disconnected"),
        _ => Ok(reply),
    }
}

pub async fn discover(nut: &Nut, secrets: &Secrets) -> Result<BTreeMap<String, String>> {
    let mut socket = connect(nut, secrets).await?;
    ensure!(
        query(&mut socket, "LIST UPS").await? == "BEGIN LIST UPS",
        "Discovery unavailable. Enter the UPS name manually."
    );
    let mut devices = BTreeMap::new();
    for _ in 0..1024 {
        let response = line(&mut socket).await?;
        if response == "END LIST UPS" {
            return Ok(devices);
        }
        let Some((name, raw)) = response
            .strip_prefix("UPS ")
            .and_then(|s| s.split_once(' '))
        else {
            bail!("Invalid UPS list")
        };
        if crate::config::valid(name, 100, "_.-") {
            devices.insert(name.to_owned(), unquote(raw)?.chars().take(256).collect());
        }
    }
    bail!("Too many UPS devices")
}

pub async fn versions(nut: &Nut, secrets: &Secrets) -> Result<[Option<String>; 2]> {
    use tokio::time::{Duration, Instant, timeout_at};
    // One budget for the whole exchange. Keep replies received before a stall.
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut socket = timeout_at(deadline, connect(nut, secrets)).await??;
    let mut values = [None, None];
    for (index, command) in [(0, "VER"), (1, "NETVER"), (1, "PROTVER")] {
        if values[index].is_some() {
            continue;
        }
        let Ok(reply) = timeout_at(deadline, query(&mut socket, command)).await else {
            break;
        };
        if let Ok(reply) = reply
            && !reply.starts_with("ERR ")
            && !reply.is_empty()
        {
            values[index] = Some(reply.chars().take(200).collect());
        }
    }
    Ok(values)
}

pub async fn description(nut: &Nut, secrets: &Secrets, key: &str) -> Result<String> {
    ensure!(
        crate::config::valid(key, 256, "_.-"),
        "Invalid variable name"
    );
    let mut socket = connect(nut, secrets).await?;
    let field = format!("DESC {} {key}", nut.ups);
    let response = query(&mut socket, &format!("GET {field}")).await?;
    match response.strip_prefix(&format!("{field} ")) {
        Some(value) => unquote(value),
        None => bail!("Description unavailable"),
    }
}

pub async fn read(nut: &Nut, secrets: &Secrets) -> Result<Sample> {
    let mut socket = connect(nut, secrets).await?;
    let command = format!("LIST VAR {}", nut.ups);
    ensure!(
        query(&mut socket, &command).await? == format!("BEGIN {command}"),
        "UPS unavailable"
    );
    let end = format!("END {command}");
    let prefix = format!("VAR {} ", nut.ups);
    let mut sample = Sample::default();
    let mut capacity = 256 * 1024usize;
    let mut seen = std::collections::HashSet::new();
    let mut bytes = Vec::new();
    let mut lower = String::new();
    for _ in 0..4096 {
        let response = line_into(&mut socket, &mut bytes).await?;
        let response = response.trim_end();
        if response == end {
            if sample.power == Power::Unknown {
                return Ok(Sample::default());
            }
            sample.sampled_at = Some(timestamp());
            return Ok(sample);
        }
        let Some((key, raw)) = response
            .strip_prefix(&prefix)
            .and_then(|s| s.split_once(' '))
        else {
            bail!("Invalid NUT variable");
        };
        if matches!(
            key,
            "ups.status" | "battery.charge" | "battery.runtime" | "ups.load"
        ) {
            ensure!(seen.insert(key.to_owned()), "Duplicate NUT variable");
        }
        let value = unquote(raw)?;
        let number = |max| {
            value
                .parse::<f64>()
                .ok()
                .filter(|v| (0.0..=max).contains(v))
        };
        match key {
            "ups.status" => {
                sample.power = power(&value);
                sample.status = Some(value.clone());
            }
            "battery.charge" => sample.battery_percent = number(100.0),
            "battery.runtime" => sample.runtime_seconds = number(31536000.0),
            "ups.load" => sample.load_percent = number(1000.0),
            _ => {}
        }
        // Bound retained data independently of parsing the safety fields.
        // Driver configuration can contain credentials (e.g. SNMP communities).
        lower.clear();
        lower.push_str(key);
        lower.make_ascii_lowercase();
        if lower.starts_with("driver.parameter.")
            || [
                "password",
                "passwd",
                "secret",
                "token",
                "community",
                "credential",
                "privkey",
                "authkey",
            ]
            .iter()
            .any(|word| lower.contains(word))
        {
            continue;
        }
        if let Some(left) = capacity.checked_sub(key.len() + value.len()) {
            capacity = left;
            Arc::make_mut(&mut sample.variables).insert(key.into(), value);
        } else {
            sample.truncated = true;
        }
    }
    bail!("Too many NUT variables")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn authenticated_sample() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let nut = Nut {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            ups: "ups".into(),
            authenticate: true,
            secondary: false,
            backup_priority: None,
            poll_seconds: None,
            username: None,
            credential: None,
            password: None,
        };
        let server = tokio::spawn(async move {
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            for command in [r#"USERNAME "monitor""#, r#"PASSWORD "a\"b""#] {
                assert_eq!(line(&mut socket).await.unwrap(), command);
                socket.get_mut().write_all(b"OK\n").await.unwrap();
            }
            assert_eq!(line(&mut socket).await.unwrap(), "LIST VAR ups");
            socket.get_mut().write_all(b"BEGIN LIST VAR ups\nVAR ups ups.status \"OB DISCHRG\"\nVAR ups battery.runtime \"102\"\nVAR ups battery.charge \"NaN\"\nVAR ups device.serial \"secret-id\"\nVAR ups input.voltage \"120.1\"\nVAR ups driver.parameter.community \"private\"\nEND LIST VAR ups\n").await.unwrap();
        });
        let sample = read(&nut, &Secrets::test()).await.unwrap();
        server.await.unwrap();
        assert_eq!(sample.power, Power::OnBattery);
        assert_eq!(sample.runtime_seconds, Some(102.0));
        assert_eq!(sample.battery_percent, None);
        assert_eq!(sample.variables["device.serial"], "secret-id");
        assert_eq!(sample.variables["input.voltage"], "120.1");
        assert!(!sample.variables.contains_key("driver.parameter.community"));
        assert!(
            !serde_json::to_string(&sample)
                .unwrap()
                .contains("secret-id")
        );
    }

    #[tokio::test]
    async fn list_filters_credentials_and_rejects_duplicates() {
        let list = async |variables: &[u8]| {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let nut = Nut {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
                ups: "ups".into(),
                authenticate: false,
                secondary: false,
                backup_priority: None,
                poll_seconds: None,
                username: None,
                credential: None,
                password: None,
            };
            let secrets = Secrets::test();
            let (sample, _) = tokio::join!(read(&nut, &secrets), async {
                let mut socket = BufReader::new(listener.accept().await.unwrap().0);
                line(&mut socket).await.unwrap();
                let reply = [
                    b"BEGIN LIST VAR ups\r\nVAR ups ups.status \"OL\"\r\n",
                    variables,
                    b"END LIST VAR ups\r\n",
                ];
                let _ = socket.get_mut().write_all(&reply.concat()).await;
            });
            sample
        };
        let sample = list(
            b"VAR ups ups.a.long.name \"a \\\"quoted\\\" \\\\ value\"\r\nVAR ups b \"\xff\" \t\r\n\
              VAR ups Driver.Parameter.port \"x\"\nVAR ups snmpCommunity \"x\"\nVAR ups my.PassWord.2 \"x\"\n\
              VAR ups AUTHKEY \"x\"\nVAR ups c \"\"\n",
        )
        .await
        .unwrap();
        assert_eq!(
            *sample.variables,
            BTreeMap::from(
                [
                    ("ups.status", "OL"),
                    ("ups.a.long.name", r#"a "quoted" \ value"#),
                    ("b", "\u{fffd}"),
                    ("c", ""),
                ]
                .map(|(key, value)| (key.into(), value.into()))
            )
        );
        for (variables, error) in [
            (
                &b"VAR ups ups.status \"OB\"\n"[..],
                "Duplicate NUT variable",
            ),
            (
                &[b"VAR ups x \"", &[b'x'; 65536][..], b"\"\n"].concat(),
                "Incomplete NUT response",
            ),
        ] {
            assert_eq!(list(variables).await.err().unwrap().to_string(), error);
        }
    }

    #[tokio::test]
    async fn login_denial_identifies_secondary_permissions() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = BufReader::new(
            TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap(),
        );
        let (mut server, _) = listener.accept().await.unwrap();
        server
            .write_all(
                b"ERR ACCESS-DENIED private\nERR ACCESS-DENIED\nERR ALREADY-LOGGED-IN private\n",
            )
            .await
            .unwrap();
        let login = query(&mut client, "LOGIN ups")
            .await
            .unwrap_err()
            .to_string();
        assert!(login.contains("upsmon secondary"));
        let list = query(&mut client, "LIST UPS")
            .await
            .unwrap_err()
            .to_string();
        assert!(!list.contains("upsmon secondary"));
        let error = query(&mut client, "LOGIN ups")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("ALREADY-LOGGED-IN") && error.contains("this connection"));
        assert!(!error.contains("private"));
    }

    #[tokio::test]
    async fn stalled_protocol_query_keeps_the_server_version() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let nut = Nut {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            ups: "ups".into(),
            authenticate: false,
            secondary: false,
            backup_priority: None,
            poll_seconds: None,
            username: None,
            credential: None,
            password: None,
        };
        let client = tokio::spawn(async move { versions(&nut, &Secrets::test()).await });
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        assert_eq!(line(&mut socket).await.unwrap(), "VER");
        socket.get_mut().write_all(b"upsd 2.8.4\n").await.unwrap();
        assert_eq!(line(&mut socket).await.unwrap(), "NETVER");
        tokio::time::pause();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), client)
            .await
            .expect("version lookup exceeded its budget");
        assert_eq!(result.unwrap().unwrap(), [Some("upsd 2.8.4".into()), None]);
    }

    #[tokio::test]
    async fn discover_and_describe() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut nut =
            crate::config::parse(include_str!("../config.example.yaml"), &Secrets::test())
                .unwrap()
                .nut;
        nut.host = "127.0.0.1".into();
        nut.port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            for (command, reply) in [
                (
                    "LIST UPS",
                    "BEGIN LIST UPS\nUPS tower \"Office UPS\"\nUPS ups \"Back room\"\nEND LIST UPS\n",
                ),
                (
                    "GET DESC ups ups.load",
                    "DESC ups ups.load \"Load percent\"\n",
                ),
            ] {
                let mut socket = BufReader::new(listener.accept().await.unwrap().0);
                assert_eq!(line(&mut socket).await.unwrap(), command);
                socket.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let secrets = Secrets::test();
        assert_eq!(
            discover(&nut, &secrets).await.unwrap()["tower"],
            "Office UPS"
        );
        assert!(
            description(&nut, &secrets, "ups.load\nFSD ups")
                .await
                .is_err()
        );
        assert_eq!(
            description(&nut, &secrets, "ups.load").await.unwrap(),
            "Load percent"
        );
        server.await.unwrap();
    }

    #[test]
    fn flags() {
        for flags in ["LB", "OB OL", ""] {
            assert_eq!(power(flags), Power::Unknown);
        }
        assert_eq!(power("OL LB"), Power::Online);
        assert_eq!(power("OB LB CAL"), Power::Calibrating);
        assert_eq!(power("FSD CAL"), Power::ForcedShutdown);
        assert_eq!(power("FSD OL"), Power::ForcedShutdown);
        assert_eq!(power("OB LB"), Power::LowBattery);
        for (status, restored) in [
            ("OL CAL", true),
            ("CAL OL LB", true),
            ("OB CAL", false),
            ("OB OL CAL", false),
            ("FSD OL CAL", false),
        ] {
            let sample = Sample {
                power: power(status),
                status: Some(status.into()),
                ..Default::default()
            };
            assert_eq!(sample.mains_restored(), restored, "{status}");
        }
    }
}
