use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::Write,
    path::Path,
};
use tempfile::NamedTempFile;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub nut: Nut,
    #[serde(default = "interval")]
    pub poll_seconds: u64,
    pub machines: IndexMap<String, Machine>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Nut {
    pub host: String,
    #[serde(default = "nut_port")]
    pub port: u16,
    pub ups: String,
    #[serde(default)]
    pub authenticate: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    pub host: String,
    #[serde(default = "ssh_port")]
    pub port: u16,
    pub user: String,
}

#[derive(Copy, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    Local,
    #[default]
    PowerShell,
    Ssh,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    #[serde(default)]
    pub method: Method,
    #[serde(default = "dry_run")]
    pub dry_run: bool,
    pub battery_below: Option<u8>,
    pub runtime_below_seconds: Option<u64>,
    pub on_battery_seconds: Option<u64>,
    #[serde(default = "delay")]
    pub delay_seconds: u64,
    pub ssh: Option<Ssh>,
}

fn nut_port() -> u16 {
    3493
}
fn ssh_port() -> u16 {
    22
}
fn interval() -> u64 {
    5
}
fn delay() -> u64 {
    60
}
fn dry_run() -> bool {
    true
}

pub struct Secrets(HashMap<String, String>);

impl Secrets {
    pub fn load(dir: &Path, initialize: bool) -> Result<Self> {
        let file = dir.join(".env");
        if initialize && !file.try_exists()? && env::var_os("WNC_ADMIN_TOKEN").is_none() {
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes)?;
            let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let mut tmp = NamedTempFile::new_in(dir)?;
            writeln!(tmp, "WNC_ADMIN_TOKEN={token}")?;
            tmp.persist_noclobber(&file)?;
            println!("Created administrator token in {}", file.display());
        }
        let mut values = HashMap::new();
        if file.try_exists()? {
            let raw = fs::read_to_string(&file)?;
            for line in raw.trim_start_matches('\u{feff}').lines() {
                if line.trim().is_empty() || line.trim_start().starts_with('#') {
                    continue;
                }
                let (key, value) = line.split_once('=').context("Expected KEY=value in .env")?;
                values.insert(key.trim().to_owned(), value.to_owned());
            }
        }
        values.extend(env::vars_os().filter_map(|(k, v)| {
            let key = k.to_str()?.to_ascii_uppercase();
            (key.starts_with("WNC_") || key.starts_with("NUT_"))
                .then(|| (key, v.to_string_lossy().into_owned()))
        }));
        Ok(Self(values))
    }

    pub fn get(&self, key: &str) -> &str {
        self.0.get(key).map(String::as_str).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn test() -> Self {
        Self(HashMap::from([
            ("WNC_ADMIN_TOKEN".into(), "A".repeat(32)),
            ("WNC_AGENT_DESKTOP".into(), "B".repeat(32)),
            ("NUT_USERNAME".into(), "monitor".into()),
            ("NUT_PASSWORD".into(), "a\"b".into()),
        ]))
    }
}

pub fn agent_key(name: &str) -> String {
    format!("WNC_AGENT_{}", name.to_ascii_uppercase())
}

fn valid(value: &str, max: usize, extra: &str) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

fn host(value: &str) -> bool {
    valid(value, 253, ".:-") && value.as_bytes()[0].is_ascii_alphanumeric()
}

pub fn parse(raw: &str, secrets: &Secrets) -> Result<Config> {
    ensure!(raw.len() <= 65536, "Configuration exceeds 64 KiB");
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget!{max_aliases: 0},
        strict_booleans: true,
    };
    let config: Config = serde_saphyr::from_str_with_options(raw, options)?;
    let nut = &config.nut;
    ensure!(
        host(&nut.host) && nut.port != 0 && valid(&nut.ups, 100, "_.-"),
        "Invalid NUT host, port or UPS name"
    );
    if nut.authenticate {
        for key in ["NUT_USERNAME", "NUT_PASSWORD"] {
            let v = secrets.get(key);
            ensure!(
                !v.is_empty() && !v.chars().any(char::is_control),
                "Set {key} to a printable value"
            );
        }
    }
    ensure!(
        (1..=60).contains(&config.poll_seconds),
        "poll_seconds must be 1–60"
    );
    ensure!(
        (1..=64).contains(&config.machines.len()),
        "Configure 1–64 machines"
    );
    let mut keys = vec!["WNC_ADMIN_TOKEN".to_owned()];
    let mut local = false;
    for (id, m) in &config.machines {
        ensure!(
            valid(id, 48, "_")
                && id.as_bytes()[0].is_ascii_lowercase()
                && !id.contains(|c: char| c.is_ascii_uppercase()),
            "Invalid machine ID {id}"
        );
        ensure!(
            m.battery_below.unwrap_or(0) <= 100
                && m.delay_seconds <= 604800
                && m.on_battery_seconds.unwrap_or(0) <= 604800
                && m.runtime_below_seconds.unwrap_or(0) <= 604800,
            "Invalid threshold or delay for {id}"
        );
        ensure!(
            (m.method == Method::Ssh) == m.ssh.is_some(),
            "Only SSH machines require an ssh section"
        );
        if let Some(ssh) = &m.ssh {
            ensure!(
                host(&ssh.host)
                    && ssh.port != 0
                    && valid(&ssh.user, 64, "_.-")
                    && !ssh.user.starts_with(['.', '-']),
                "Invalid SSH settings for {id}"
            );
        }
        if m.method == Method::Local {
            ensure!(!local, "Only one machine can use local shutdown");
            local = true;
        }
        if m.method == Method::PowerShell {
            keys.push(agent_key(id));
        }
    }
    let mut tokens = HashSet::new();
    for key in keys {
        let token = secrets.get(&key);
        ensure!(
            token.len() >= 32 && token.bytes().all(|b| b.is_ascii_alphanumeric()),
            "Set {key} to at least 32 alphanumeric characters"
        );
        ensure!(
            tokens.insert(token),
            "Use a distinct token for each machine and administrator"
        );
    }
    Ok(config)
}

pub fn read(path: &Path) -> Result<String> {
    Ok(normalize(&fs::read_to_string(path)?))
}

pub fn normalize(raw: &str) -> String {
    raw.trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

pub fn write(path: &Path, raw: &str) -> Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(raw.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_yaml_and_credentials() {
        let example = include_str!("../config.example.yaml");
        let mut secrets = Secrets::test();
        for bad in [
            "extra: true",
            "poll_seconds: 1",
            "  spare: {method: ssh}",
            "  bad-name: {}",
            "  second: {method: local}",
            "  desktop: {}",
            "  missing_token: {}",
            "  other: {method: local, battery_below: 101}",
        ] {
            assert!(
                parse(&format!("{example}\n{bad}"), &secrets).is_err(),
                "{bad}"
            );
        }
        let old = example.replace("method: local", "");
        assert!(parse(&old, &secrets).unwrap().machines["desktop"].method == Method::PowerShell);
        assert!(
            parse(
                &old.replace("battery_below: 25", "battery_below: &setting 25")
                    .replace("delay_seconds: 60", "delay_seconds: *setting"),
                &secrets
            )
            .is_err()
        );
        secrets.0.insert("WNC_ADMIN_TOKEN".into(), "B".repeat(32));
        assert!(parse(&old, &secrets).is_err());
    }
}
