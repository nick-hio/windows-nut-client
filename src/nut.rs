use crate::config::{Nut, Secrets};
use anyhow::{Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};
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
    reader.take(65536).read_until(b'\n', &mut bytes).await?;
    ensure!(bytes.last() == Some(&b'\n'), "Incomplete NUT response");
    Ok(String::from_utf8_lossy(&bytes).trim_end().to_owned())
}

fn unquote(raw: &str) -> Result<String> {
    let mut value = String::new();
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

pub async fn read(nut: &Nut, secrets: &Secrets) -> Result<Sample> {
    let mut socket = BufReader::new(TcpStream::connect((nut.host.as_str(), nut.port)).await?);
    if nut.authenticate {
        for field in ["USERNAME", "PASSWORD"] {
            let value = secrets
                .get(&format!("NUT_{field}"))
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            socket
                .get_mut()
                .write_all(format!("{field} \"{value}\"\n").as_bytes())
                .await?;
            ensure!(line(&mut socket).await? == "OK", "NUT login failed");
        }
    }
    let query = format!("LIST VAR {}", nut.ups);
    socket
        .get_mut()
        .write_all(format!("{query}\n").as_bytes())
        .await?;
    match line(&mut socket).await?.as_str() {
        "ERR DATA-STALE" => bail!("NUT data is stale"),
        "ERR ACCESS-DENIED" => bail!("NUT access denied"),
        "ERR UNKNOWN-UPS" => bail!("Unknown UPS name"),
        "ERR DRIVER-NOT-CONNECTED" => bail!("NUT driver disconnected"),
        response => ensure!(response == format!("BEGIN {query}"), "UPS unavailable"),
    }
    let end = format!("END {query}");
    let prefix = format!("VAR {} ", nut.ups);
    let mut sample = Sample::default();
    let mut capacity = 256 * 1024usize;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..4096 {
        let response = line(&mut socket).await?;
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
        let lower = key.to_ascii_lowercase();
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
