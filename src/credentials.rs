//! The dashboard and configuration backups carry opaque references only.
//! Bind each password to its NUT endpoint so a draft cannot redirect it.
use crate::config::{Config, Nut, write_bytes};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Serialize, Deserialize)]
struct Login {
    host: String,
    port: u16,
    ups: String,
    password: String,
}

impl Login {
    fn matches(&self, n: &Nut) -> bool {
        self.host.eq_ignore_ascii_case(&n.host) && self.port == n.port && self.ups == n.ups
    }
}

type Bundle = BTreeMap<String, Login>;

#[cfg(windows)]
fn protect(input: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    crate::auth::protect(input, encrypt)
}

#[cfg(not(windows))]
fn protect(_: &[u8], _: bool) -> Result<Vec<u8>> {
    anyhow::bail!("Saving UPS passwords requires Windows DPAPI")
}

pub fn load(path: &Path, config: &mut Config) -> Result<()> {
    if !config.devices().any(|n| n.credential.is_some()) {
        return Ok(());
    }
    let raw = std::fs::read(path.with_added_extension("nut-credentials"))
        .context("Cannot read encrypted UPS passwords")?;
    let logins: Bundle = serde_json::from_slice(&protect(&raw, false)?)
        .map_err(|_| anyhow::anyhow!("Invalid UPS credential file"))?;
    // Attach all valid passwords even if another device's login is missing.
    let mut missing = false;
    for n in config.devices_mut() {
        if let Some(id) = &n.credential {
            n.password = logins
                .get(id)
                .filter(|l| l.matches(n))
                .map(|l| l.password.clone());
            missing |= n.password.is_none();
        }
    }
    anyhow::ensure!(!missing, "UPS password missing or endpoint changed");
    Ok(())
}

pub fn save(path: &Path, old: &Config, new: &Config) -> Result<()> {
    // Keep both revisions readable if config.yaml replacement fails or the
    // user needs to restore the last backup. Drop older unused credentials.
    let destination = path.with_added_extension("nut-credentials");
    let missing = old
        .devices()
        .any(|n| n.credential.is_some() && n.password.is_none());
    // Leave an unreadable file intact on unrelated saves.
    if missing
        && !new
            .devices()
            .any(|n| n.credential.is_some() && !old.devices().any(|o| o.credential == n.credential))
    {
        return Ok(());
    }
    let mut logins = Bundle::new();
    for n in old.devices().chain(new.devices()) {
        if let (Some(id), Some(password)) = (&n.credential, &n.password) {
            logins.insert(
                id.clone(),
                Login {
                    host: n.host.clone(),
                    port: n.port,
                    ups: n.ups.clone(),
                    password: password.clone(),
                },
            );
        }
    }
    if logins.is_empty() && !destination.try_exists()? {
        return Ok(());
    }
    let sealed = protect(&serde_json::to_vec(&logins)?, true)?;
    // A transient read failure must not cost the user other devices' passwords.
    if missing && destination.try_exists()? && !old.devices().any(|n| n.password.is_some()) {
        // A previous attempt may have replaced only the password file.
        let backup = destination.with_added_extension("bak");
        if !backup.try_exists()? {
            write_bytes(&backup, &std::fs::read(&destination)?)?;
        }
    }
    write_bytes(&destination, &sealed)
}

#[test]
fn passwords_are_write_only() {
    let mut config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    config.nut.password = Some("sample-only".into());
    assert!(
        !serde_json::to_string(&config)
            .unwrap()
            .contains("sample-only")
    );
    let yaml = serde_saphyr::to_string(&config).unwrap();
    assert!(!yaml.contains("sample-only"));
    let bad = yaml.replace("nut:", "nut:\n  password: sample-only");
    assert!(crate::config::parse(&bad, &crate::config::Secrets::test()).is_err());
}

#[cfg(all(test, windows))]
#[test]
fn dpapi_round_trip_preserves_previous_backup_and_rejects_redirection() {
    use crate::config::{Secrets, parse};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let example = include_str!("../config.example.yaml");
    let make = |password: &str| {
        let mut config = parse(example, &Secrets::test()).unwrap();
        config.nut.authenticate = true;
        config.nut.username = Some("monitor".into());
        config.nut.credential = Some(crate::auth::random().unwrap());
        config.nut.password = Some(password.into());
        config
    };
    let old = make("old sample password");
    let new = make("new sample password");
    save(&path, &old, &new).unwrap();
    let ciphertext = std::fs::read(path.with_added_extension("nut-credentials")).unwrap();
    for config in [&old, &new] {
        let secret = config.nut.password.as_deref().unwrap();
        assert!(
            !ciphertext
                .windows(secret.len())
                .any(|s| s == secret.as_bytes())
        );
        let yaml = serde_saphyr::to_string(config).unwrap();
        assert!(!yaml.contains(secret));
        assert!(!serde_json::to_string(config).unwrap().contains(secret));
        let mut restored = parse(&yaml, &Secrets::test()).unwrap();
        load(&path, &mut restored).unwrap();
        assert!(restored == *config);
        restored.nut.host = "elsewhere".into();
        assert!(load(&path, &mut restored).is_err());
    }
    // Simulate a failed read at startup, followed by a replacement password.
    let mut unavailable = old;
    unavailable.nut.password = None;
    save(&path, &unavailable, &unavailable).unwrap();
    assert_eq!(
        std::fs::read(path.with_added_extension("nut-credentials")).unwrap(),
        ciphertext
    );
    save(&path, &unavailable, &new).unwrap();
    // Retry with the old configuration if replacing the YAML failed.
    save(&path, &unavailable, &new).unwrap();
    assert_eq!(
        std::fs::read(path.with_added_extension("nut-credentials.bak")).unwrap(),
        ciphertext
    );
}
