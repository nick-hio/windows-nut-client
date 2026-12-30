use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, env, fs, io::Write, path::Path};
use tempfile::NamedTempFile;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub nut: Nut,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional: Vec<Nut>,
    #[serde(default = "interval")]
    pub poll_seconds: u64,
    #[serde(default = "enabled")]
    pub power_api_enabled: bool,
    #[serde(default = "enabled")]
    pub keep_running_on_close: bool,
    #[serde(default = "enabled")]
    pub notifications: bool,
    pub shutdown: Shutdown,
    // Older YAML without this key must keep unlimited history on upgrade.
    #[serde(default)]
    pub history_days: u32,
    #[serde(default)]
    pub updates: Schedule,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Nut {
    pub host: String,
    #[serde(default = "nut_port")]
    pub port: u16,
    pub ups: String,
    #[serde(default)]
    pub authenticate: bool,
    #[serde(default)]
    pub secondary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_priority: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    // Only a validated password from the encrypted bundle or a pending edit.
    #[serde(skip)]
    pub password: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Clone, Copy, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    #[default]
    Shutdown,
    Sleep,
    Hibernate,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Shutdown {
    #[serde(default)]
    pub action: PowerAction,
    #[serde(default = "enabled")]
    pub dry_run: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub force: bool,
    pub contact_loss_seconds: Option<u64>,
    pub battery_below: Option<u8>,
    pub runtime_below_seconds: Option<u64>,
    pub on_battery_seconds: Option<u64>,
    #[serde(default = "delay")]
    pub delay_seconds: u64,
}

#[derive(Deserialize, Serialize, PartialEq, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Schedule {
    pub enabled: bool,
    pub day: u32,
    pub time: String,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            enabled: false,
            day: 0,
            time: "03:00".into(),
        }
    }
}

fn nut_port() -> u16 {
    3493
}
fn interval() -> u64 {
    5
}
fn delay() -> u64 {
    60
}
fn enabled() -> bool {
    true
}

#[derive(PartialEq)]
pub struct Secrets(HashMap<String, String>);

impl Secrets {
    pub fn load(dir: &Path) -> Result<Self> {
        let file = dir.join(".env");
        let mut values = HashMap::new();
        let executable_env = env::current_exe()?.with_file_name(".env");
        for source in [&executable_env, &file] {
            if !source.try_exists()? {
                continue;
            }
            let raw = fs::read_to_string(source)?;
            for line in raw.trim_start_matches('\u{feff}').lines() {
                if line.trim().is_empty() || line.trim_start().starts_with('#') {
                    continue;
                }
                let (key, value) = line.split_once('=').context("Expected KEY=value in .env")?;
                values.insert(key.trim().to_ascii_uppercase(), value.to_owned());
            }
        }
        values.extend(env::vars_os().filter_map(|(k, v)| {
            let key = k.to_str()?.to_ascii_uppercase();
            if key == "WNC_ADMIN_TOKEN" && v.is_empty() {
                return None;
            }
            matches!(
                key.as_str(),
                "WNC_HOST" | "WNC_PORT" | "WNC_ADMIN_TOKEN" | "NUT_USERNAME" | "NUT_PASSWORD"
            )
            .then(|| (key, v.to_string_lossy().into_owned()))
        }));
        Ok(Self(values))
    }

    pub fn has_nut_login(&self) -> bool {
        !self.get("NUT_USERNAME").is_empty() && !self.get("NUT_PASSWORD").is_empty()
    }

    pub fn same_runtime_settings(&self, other: &Self) -> bool {
        self.0
            .keys()
            .chain(other.0.keys())
            .all(|key| key == "WNC_ADMIN_TOKEN" || self.0.get(key) == other.0.get(key))
    }

    pub fn get(&self, key: &str) -> &str {
        self.0.get(key).map(String::as_str).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn test() -> Self {
        Self(HashMap::from([
            ("WNC_ADMIN_TOKEN".into(), "A".repeat(32)),
            ("NUT_USERNAME".into(), "monitor".into()),
            ("NUT_PASSWORD".into(), "a\"b".into()),
        ]))
    }
}

pub fn valid(value: &str, max: usize, extra: &str) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

fn host(value: &str) -> bool {
    value.parse::<std::net::Ipv6Addr>().is_ok()
        || (valid(value, 253, ".-") && value.as_bytes()[0].is_ascii_alphanumeric())
}

impl Config {
    pub fn backups(&self) -> impl Iterator<Item = &Nut> {
        self.additional
            .iter()
            .filter(|n| n.backup_priority.is_some())
    }

    pub fn interval(&self, nut: &Nut) -> u64 {
        nut.poll_seconds.unwrap_or(self.poll_seconds)
    }

    pub fn main_interval(&self) -> u64 {
        self.interval(&self.nut)
    }

    // Device identities are unique. Rank and list order only choose
    // which online backup is displayed, so neither resets the rule engine.
    pub fn same_backups(&self, other: &Self) -> bool {
        self.backups().count() == other.backups().count()
            && self.backups().all(|n| {
                other
                    .backups()
                    .any(|old| old.same_poll(n) && self.interval(n) == other.interval(old))
            })
    }

    pub fn devices(&self) -> impl Iterator<Item = &Nut> {
        std::iter::once(&self.nut).chain(&self.additional)
    }

    pub fn devices_mut(&mut self) -> impl Iterator<Item = &mut Nut> {
        std::iter::once(&mut self.nut).chain(&mut self.additional)
    }
}

impl Nut {
    pub fn same_poll(&self, other: &Self) -> bool {
        if self == other {
            return true;
        }
        // Compare resolved intervals separately so pinning the current
        // default does not restart polling or cancel a pending action.
        self.backup_priority.is_some() == other.backup_priority.is_some()
            && self.ups == other.ups
            && self
                == &Self {
                    backup_priority: self.backup_priority,
                    poll_seconds: self.poll_seconds,
                    ..other.clone()
                }
    }

    pub fn same_server(&self, other: &Self) -> bool {
        self.host.eq_ignore_ascii_case(&other.host) && self.port == other.port
    }

    pub fn source(&self) -> String {
        format!("{} @ {}:{}", self.ups, self.host, self.port)
    }
}

pub fn block_yaml(value: &impl Serialize) -> Result<String> {
    let options = serde_saphyr::ser_options! { compact_list_indent: false };
    Ok(serde_saphyr::to_string_with_options(value, options)?)
}

pub fn parse(raw: &str, secrets: &Secrets) -> Result<Config> {
    ensure!(raw.len() <= 65536, "Configuration exceeds 64 KiB");
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget!{max_aliases: 0},
        strict_booleans: true,
    };
    let config: Config = serde_saphyr::from_str_with_options(raw, options)?;
    ensure!(
        config.additional.len() <= 15,
        "Monitor up to 16 UPS devices"
    );
    let mut ranks = std::collections::HashSet::new();
    ensure!(
        config.nut.backup_priority.is_none()
            && config.backups().all(|n| {
                n.backup_priority
                    .is_some_and(|rank| (1..=15).contains(&rank) && ranks.insert(rank))
            }),
        "Use unique backup priorities from 1 to 15 on additional UPS devices only"
    );
    let devices = config.devices();
    let mut seen = std::collections::HashSet::new();
    for (index, nut) in config.devices().enumerate() {
        ensure!(
            host(&nut.host) && nut.port != 0 && valid(&nut.ups, 100, "_.-"),
            "Invalid NUT host, port or UPS name for device {}",
            index + 1
        );
        ensure!(
            seen.insert((nut.host.to_ascii_lowercase(), nut.port, &nut.ups)),
            "Duplicate UPS: {}",
            nut.source()
        );
        ensure!(
            nut.username.is_some() == nut.credential.is_some()
                && nut
                    .username
                    .as_ref()
                    .is_none_or(|u| !u.trim().is_empty() && !u.chars().any(char::is_control))
                && nut
                    .credential
                    .as_ref()
                    .is_none_or(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())),
            "Enter a username and password for device {}",
            index + 1
        );
        ensure!(
            !nut.authenticate || nut.credential.is_some() || nut.same_server(&config.nut),
            "Enter a username and password for devices on another NUT server"
        );
    }
    ensure!(
        config.additional.iter().all(|n| !n.secondary),
        "Only the main UPS can register as secondary"
    );
    ensure!(
        !config.nut.secondary || config.nut.authenticate,
        "Secondary registration requires authentication"
    );
    if devices
        .into_iter()
        .any(|n| n.authenticate && n.credential.is_none())
    {
        for key in ["NUT_USERNAME", "NUT_PASSWORD"] {
            let v = secrets.get(key);
            ensure!(
                !v.is_empty() && !v.chars().any(char::is_control),
                "Set {key} to a printable value"
            );
        }
    }
    ensure!(
        (1..=60).contains(&config.poll_seconds)
            && config
                .devices()
                .all(|n| (1..=60).contains(&config.interval(n))),
        "poll_seconds must be 1–60"
    );
    ensure!(
        config.history_days <= 36500,
        "Retention must be 0–36500 days"
    );
    ensure!(
        config.updates.day < 7
            && config.updates.time.len() == 5
            && chrono::NaiveTime::parse_from_str(&config.updates.time, "%H:%M").is_ok(),
        "Use day 0–6 and HH:MM for updates"
    );
    let rules = &config.shutdown;
    ensure!(
        rules.battery_below.unwrap_or(0) <= 100
            && rules.delay_seconds <= 604800
            && rules.on_battery_seconds.unwrap_or(0) <= 604800
            && rules.runtime_below_seconds.unwrap_or(0) <= 604800,
        "Invalid shutdown threshold or delay"
    );
    ensure!(
        rules
            .contact_loss_seconds
            .is_none_or(|s| (config.main_interval() * 2..=604800).contains(&s)),
        "contact_loss_seconds must be null or between twice the main UPS poll interval and 604800"
    );
    Ok(config)
}

pub fn read(path: &Path) -> Result<String> {
    Ok(normalize(&fs::read_to_string(path)?))
}

pub fn digest(raw: &str) -> String {
    Sha256::digest(raw.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// Compare the parsed source including its comments, then bind the installer
// to the actual bytes on disk (which may include a BOM or Windows newlines).
#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
pub fn installation_hash(path: &Path, active: &str) -> Result<String> {
    let saved = fs::read_to_string(path)?;
    ensure!(
        normalize(&saved) == active,
        "Settings changed on disk. Restart WNC before switching to the service."
    );
    Ok(digest(&saved))
}

pub fn normalize(raw: &str) -> String {
    raw.trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

pub fn write(path: &Path, raw: &str) -> Result<()> {
    write_bytes(path, raw.as_bytes())
}

pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_requires_the_active_settings_and_hashes_exact_file_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let saved = "\u{feff}shutdown: {dry_run: true}\r\n";
        fs::write(&path, saved).unwrap();
        let active = read(&path).unwrap();
        assert_eq!(installation_hash(&path, &active).unwrap(), digest(saved));
        fs::write(&path, "shutdown: {dry_run: false}\r\n").unwrap();
        assert!(installation_hash(&path, &active).is_err());
    }

    #[test]
    fn poll_overrides_inherit_and_validate_the_main_contact_timeout() {
        let secrets = Secrets::test();
        let raw = "nut: {host: server, ups: pc, poll_seconds: 4}
additional: [{host: server, ups: rack}, {host: server, ups: floor, poll_seconds: 60}]
poll_seconds: 15
shutdown: {contact_loss_seconds: 8}";
        let config = parse(raw, &secrets).unwrap();
        assert_eq!(config.main_interval(), 4);
        assert_eq!(config.interval(&config.additional[0]), 15);
        assert_eq!(config.interval(&config.additional[1]), 60);
        let saved = serde_saphyr::to_string(&config).unwrap();
        assert_eq!(saved.matches("poll_seconds:").count(), 3);
        assert!(parse(&raw.replace("seconds: 8", "seconds: 7"), &secrets).is_err());
        for invalid in ["0", "61"] {
            assert!(parse(&raw.replace("60", invalid), &secrets).is_err());
        }
    }

    #[test]
    fn monitor_only_targets_are_distinct_and_cannot_redirect_credentials() {
        let base = "nut: {host: server, ups: pc}\nshutdown: {}\n";
        let secrets = Secrets::test();
        let single = parse(base, &secrets).unwrap();
        assert!(single.additional.is_empty());
        assert!(
            !serde_saphyr::to_string(&single)
                .unwrap()
                .contains("additional")
        );
        let check = |target| parse(&format!("{base}additional: [{target}]"), &secrets);
        for invalid in [
            "{host: SERVER, ups: pc}",
            "{host: server, ups: rack}, {host: SERVER, ups: rack}",
            "{host: server, ups: rack, authenticate: true, secondary: true}",
            "{host: elsewhere, ups: rack, authenticate: true}",
            "{host: server, port: 3494, ups: rack, authenticate: true}",
            "{host: server, ups: 'bad name'}",
            "{host: server, ups: rack, port: 0}",
        ] {
            assert!(check(invalid).is_err(), "{invalid}");
        }
        assert!(
            check("{host: server, ups: rack, authenticate: true}, {host: elsewhere, ups: pc}")
                .is_ok()
        );
        let targets = (0..16)
            .map(|i| format!("{{host: server, ups: rack{i}}}"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(check(&targets).is_err());
    }

    #[test]
    fn validate_yaml_and_credentials() {
        let example = include_str!("../config.example.yaml");
        let mut secrets = Secrets::test();
        assert!(parse(example, &secrets).unwrap().shutdown.dry_run);
        let minimal = "nut: {host: localhost, ups: ups}\nshutdown: {}";
        let defaults = parse(minimal, &secrets).unwrap();
        assert!(defaults.shutdown.dry_run);
        assert!(defaults.keep_running_on_close && defaults.power_api_enabled);
        for bad in [
            "power_api_enabled: true",
            "keep_running_on_close: true",
            "extra: true",
            "poll_seconds: 1",
            "  dry_run: false",
            "  method: ssh",
            "  ssh: {host: pc}",
            "  method: powershell",
            "machines: {pc: {method: local}}",
        ] {
            assert!(
                parse(&format!("{example}\n{bad}"), &secrets).is_err(),
                "{bad}"
            );
        }
        for old in [
            "{method: powershell}",
            "{method: ssh}",
            "{method: local}",
            "{dry_run: false}",
        ] {
            assert!(
                parse(
                    &format!("nut: {{host: localhost, ups: ups}}\nmachines: {{pc: {old}}}"),
                    &secrets
                )
                .is_err()
            );
        }
        for bad in [
            "contact_loss_seconds: 0",
            "contact_loss_seconds: 9",
            "contact_loss_seconds: 604801",
            "battery_below: 101",
            "delay_seconds: 604801",
            "dry_run: no",
            "battery_below: &setting 25, delay_seconds: *setting",
        ] {
            assert!(parse(&minimal.replace("{}", &format!("{{{bad}}}")), &secrets).is_err());
        }
        secrets.0.remove("WNC_ADMIN_TOKEN");
        assert!(parse(example, &secrets).is_ok());
    }
}

#[test]
fn only_additional_devices_can_hold_unique_backup_ranks() {
    let base = include_str!("../config.example.yaml");
    let secrets = Secrets::test();
    let ranked = |a, b| {
        parse(
            &format!(
                "{base}additional: [{{host: one, ups: a, backup_priority: {a}}}, {{host: two, ups: b, backup_priority: {b}}}]"
            ),
            &secrets,
        )
    };
    assert!(ranked(1, 15).is_ok());
    for (a, b) in [(0, 1), (16, 1), (2, 2)] {
        assert!(ranked(a, b).is_err());
    }
    assert!(
        parse(
            &base.replace("nut:", "nut:\n  backup_priority: 1"),
            &secrets
        )
        .is_err()
    );
}
