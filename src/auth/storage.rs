//! Keep credentials independent of the disposable history archive. A NULL
//! verifier is an initialized, passwordless monitor. A missing row is an error.
use super::Auth;
use anyhow::{Result, ensure};
use argon2::PasswordHash;
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};
use tempfile::NamedTempFile;

#[cfg(windows)]
pub(crate) fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input lives through the synchronous call. DPAPI allocates the
    // output on success. Machine scope allows migration to the SYSTEM service.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(!output.pbData.is_null(), "Invalid password data");
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

// Non-Windows development builds can exercise the same database and Argon2
// paths without the Windows data protection API.
#[cfg(not(windows))]
fn protect(bytes: &[u8], _: bool) -> Result<Vec<u8>> {
    Ok(bytes.to_vec())
}

fn validate(hash: String) -> Result<String> {
    ensure!(
        PasswordHash::new(&hash).is_ok(),
        "Invalid password verifier"
    );
    Ok(hash)
}

pub fn check(path: &Path) -> Result<Auth> {
    read(path, OpenFlags::SQLITE_OPEN_READ_ONLY, false)
}

const VERSION_ERROR: &str =
    "Unsupported dashboard database version. Keep the file and use a compatible WNC release.";

fn version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA user_version", [], |r| r.get(0))
}

// Password reset can repair a damaged store, but it must not downgrade a
// newer one. Check both at code issuance and when using an outstanding code.
pub(super) fn check_reset(path: &Path) -> Result<()> {
    let file = path.with_added_extension("auth.sqlite3");
    if file.try_exists()? {
        let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        match version(&db) {
            Ok(0) => {}
            Ok(_) => anyhow::bail!(VERSION_ERROR),
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
                ) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn read(path: &Path, flags: OpenFlags, clean_up: bool) -> Result<Auth> {
    let file = path.with_added_extension("auth.sqlite3");
    let legacy = path.with_added_extension("password");
    let legacy_hash = legacy
        .try_exists()?
        .then(|| validate(fs::read_to_string(legacy)?))
        .transpose()?;
    if !file.try_exists()? {
        return Ok(Auth {
            hash: legacy_hash,
            ..Auth::default()
        });
    }
    // Startup allows SQLite to recover an interrupted transaction. A check
    // must never create a database or modify an existing one.
    let db = Connection::open_with_flags(file, flags)?;
    ensure!(version(&db)? == 0, crate::Preflight(VERSION_ERROR));
    let (blob, pinned): (Option<Vec<u8>>, bool) = db.query_row(
        "SELECT verifier, pin_nut FROM admin WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let hash = blob
        .map(|data| validate(String::from_utf8(protect(&data, false)?)?))
        .transpose()?;
    // An older binary may have set or reset the password during a downgrade.
    // Only an identical verifier is safe to treat as a migration leftover.
    ensure!(
        legacy_hash.is_none() || legacy_hash == hash,
        "Conflicting dashboard credentials. Use --reset-password."
    );
    if clean_up && legacy_hash.is_some() {
        remove_legacy(path);
    }
    Ok(Auth {
        hash,
        pinned,
        ..Auth::default()
    })
}

pub fn initialize(path: &Path, seed: &str, updating: bool) -> Result<Auth> {
    let mut auth = read(path, OpenFlags::SQLITE_OPEN_READ_WRITE, !updating)?;
    if path.with_added_extension("auth.sqlite3").try_exists()? {
        return Ok(auth);
    }
    let legacy = auth.hash.is_some();
    if !legacy && !seed.is_empty() {
        if seed.chars().count() < 12 {
            crate::log::record(
                path.parent().unwrap(),
                "Short initial dashboard password. Use --reset-password to choose at least 12 characters.",
            );
        }
        auth.hash = Some(super::hash_password(seed)?);
    }
    // Prepare the encrypted file now and publish it at the update handoff.
    let prepared = prepare(path, auth.hash.as_deref(), false);
    let result = match prepared {
        Ok(temp) if updating => {
            auth.pending = Some(temp);
            return Ok(auth);
        }
        Ok(temp) => publish(path, temp, false),
        Err(e) => Err(e),
    };
    if legacy && !updating && result.is_err() {
        crate::log::record(
            path.parent().unwrap(),
            "Using the existing password. Migration deferred until restart.",
        );
    } else {
        result?;
    }
    Ok(auth)
}

pub(super) fn prepare(path: &Path, hash: Option<&str>, pinned: bool) -> Result<NamedTempFile> {
    let blob = hash.map(|h| protect(h.as_bytes(), true)).transpose()?;
    let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let db = Connection::open(temp.path())?;
    db.execute(
        "CREATE TABLE admin(id INTEGER PRIMARY KEY CHECK(id=1), verifier BLOB, pin_nut INTEGER NOT NULL)",
        [],
    )?;
    db.execute("INSERT INTO admin VALUES(1, ?, ?)", (blob, pinned))?;
    drop(db);
    Ok(temp)
}

/// Returns whether the legacy file is gone. A matching copy is harmless
/// during migration, but a different verifier would break the next login.
pub(super) fn publish(path: &Path, temp: NamedTempFile, replace: bool) -> Result<bool> {
    let file = path.with_added_extension("auth.sqlite3");
    if replace {
        check_reset(path)?;
        temp.persist(file)?;
    } else {
        temp.persist_noclobber(file)?;
    }
    Ok(remove_legacy(path))
}

pub(super) fn remove_legacy(path: &Path) -> bool {
    let legacy = path.with_added_extension("password");
    if let Err(e) = fs::remove_file(legacy)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        crate::log::record(
            path.parent().unwrap(),
            "Could not remove legacy password file",
        );
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(path: &Path, seed: &str, updating: bool) -> Result<Option<String>> {
        Ok(initialize(path, seed, updating)?.hash)
    }

    // cargo passes these on to each platform's C compiler.
    #[test]
    fn bundled_sqlite_leaves_out_the_parts_named_in_the_cargo_config() {
        let db = Connection::open_in_memory().unwrap();
        for (option, expected) in [
            ("ENABLE_FTS3", false),
            ("ENABLE_FTS5", false),
            ("ENABLE_RTREE", false),
            ("OMIT_LOAD_EXTENSION", true),
        ] {
            let used: bool = db
                .query_row("SELECT sqlite_compileoption_used(?1)", [option], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(used, expected, "{option}");
        }
    }

    #[test]
    fn passwordless_is_persistent_and_check_has_no_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        check(&path).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(load(&path, "", false).unwrap(), None);
        assert_eq!(load(&path, "late seed", false).unwrap(), None);
        let db = Connection::open(path.with_added_extension("auth.sqlite3")).unwrap();
        db.execute("DELETE FROM admin", []).unwrap();
        assert!(load(&path, "another seed", false).is_err());
    }

    #[test]
    fn unsupported_credentials_are_not_reinitialized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        load(&path, "", false).unwrap();
        let file = path.with_added_extension("auth.sqlite3");
        Connection::open(&file)
            .unwrap()
            .execute_batch("PRAGMA user_version=1")
            .unwrap();
        let original = fs::read(&file).unwrap();
        assert!(check(&path).is_err());
        assert!(Auth::load(&path, "replacement seed", true).locked);
        assert!(crate::auth::reset(&path).is_err());
        assert!(!path.with_added_extension("reset").exists());
        assert!(publish(&path, prepare(&path, None, false).unwrap(), true).is_err());
        assert_eq!(fs::read(&file).unwrap(), original);
        fs::write(&file, "damaged").unwrap();
        publish(&path, prepare(&path, None, false).unwrap(), true).unwrap();
        assert!(check(&path).unwrap().passwordless());
    }

    #[test]
    fn password_set_during_manual_downgrade_requires_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        assert_eq!(load(&path, "", false).unwrap(), None);
        let hash = crate::auth::hash_password("legacy password").unwrap();
        fs::write(path.with_added_extension("password"), &hash).unwrap();
        let auth = Auth::load(&path, "ignore this", false);
        assert!(auth.locked && !auth.passwordless());
        assert!(check(&path).is_err());
        publish(&path, prepare(&path, Some(&hash), false).unwrap(), true).unwrap();
        assert_eq!(load(&path, "", false).unwrap(), Some(hash));
    }

    #[test]
    fn legacy_reset_must_not_reactivate_the_previous_database_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let legacy = path.with_added_extension("password");
        let original = load(&path, "previous password", false).unwrap().unwrap();
        // A leftover identical verifier is harmless after a migration.
        fs::write(&legacy, &original).unwrap();
        check(&path).unwrap();
        assert!(legacy.exists());
        assert_eq!(load(&path, "", false).unwrap(), Some(original));
        assert!(!legacy.exists());
        let changed = crate::auth::hash_password("reset by older version").unwrap();
        fs::write(&legacy, &changed).unwrap();
        assert!(check(&path).is_err());
        let auth = Auth::load(&path, "ignored seed", false);
        assert!(auth.locked && auth.hash.is_none() && !auth.passwordless());
        assert_eq!(fs::read_to_string(legacy).unwrap(), changed);
    }

    #[test]
    fn first_password_is_protected_and_only_explicit_writes_change_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let seed = "initial password with symbols!";
        let first = load(&path, seed, false).unwrap().unwrap();
        assert!(first.starts_with("$argon2id$"));
        let bytes = fs::read(path.with_added_extension("auth.sqlite3")).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(seed));
        #[cfg(windows)]
        assert!(!String::from_utf8_lossy(&bytes).contains(&first));
        assert_eq!(load(&path, "changed", false).unwrap().unwrap(), first);
        let replacement = crate::auth::hash_password("new password").unwrap();
        publish(
            &path,
            prepare(&path, Some(&replacement), false).unwrap(),
            true,
        )
        .unwrap();
        assert_eq!(load(&path, seed, false).unwrap().unwrap(), replacement);
    }

    #[test]
    fn rollback_allows_the_legacy_monitor_to_set_its_first_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let db = path.with_added_extension("auth.sqlite3");
        let seed = "initial setup token";
        let candidate = crate::auth::Auth::load(&path, seed, true);
        assert!(!candidate.passwordless());
        assert!(!db.exists());
        let hash = crate::auth::hash_password("chosen after rollback").unwrap();
        fs::write(path.with_added_extension("password"), &hash).unwrap();
        let mut retry = crate::auth::Auth::load(&path, seed, true);
        retry
            .confirm_update(&path, || {
                assert!(db.exists() && path.with_added_extension("password").exists());
                Ok(())
            })
            .unwrap();
        assert!(!path.with_added_extension("password").exists());
        assert_eq!(load(&path, seed, false).unwrap(), Some(hash));
    }

    #[test]
    fn passwordless_update_records_initialization_on_readiness() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let mut candidate = crate::auth::Auth::load(&path, "", true);
        assert!(!candidate.passwordless());
        assert!(!path.with_added_extension("auth.sqlite3").exists());
        candidate.confirm_update(&path, || Ok(())).unwrap();
        assert!(candidate.passwordless());
        assert_eq!(load(&path, "late seed", false).unwrap(), None);
    }

    #[test]
    fn handoff_requires_the_same_verifier_and_credential_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let file = path.with_added_extension("auth.sqlite3");
        let open = Auth::load(&path, "", false).identity().unwrap();
        open.verify(&path).unwrap();
        fs::remove_file(&file).unwrap();
        assert!(open.verify(&path).is_err());
        let auth = Auth::load(&path, "first password", false);
        let original = auth.identity().unwrap();
        original.verify(&path).unwrap();
        assert!(open.verify(&path).is_err());
        Connection::open(&file)
            .unwrap()
            .execute("UPDATE admin SET pin_nut=1", [])
            .unwrap();
        assert!(original.verify(&path).is_err());
        fs::remove_file(&file).unwrap();
        assert!(original.verify(&path).is_err());
        fs::write(path.with_added_extension("password"), auth.hash.unwrap()).unwrap();
        original.verify(&path).unwrap();
    }

    #[test]
    fn losing_the_helper_does_not_reseed_a_bound_dashboard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let mut auth = Auth::load(&path, "first password", true);
        let hash = auth.hash.clone().unwrap();
        assert!(
            auth.confirm_update(&path, || anyhow::bail!("helper gone"))
                .is_err()
        );
        let file = path.with_added_extension("auth.sqlite3");
        fs::remove_file(&file).unwrap();
        assert!(!auth.publish_pending(&path).unwrap());
        assert!(!auth.passwordless() && !auth.locked && !file.exists());
        assert_eq!(auth.hash, Some(hash));
    }

    #[test]
    fn failed_publication_never_opens_the_dashboard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let mut candidate = Auth::load(&path, "", true);
        fs::create_dir(path.with_added_extension("auth.sqlite3")).unwrap();
        assert!(
            candidate
                .confirm_update(&path, || panic!("Accepted failed publication"))
                .is_err()
        );
        assert!(candidate.locked);
        assert!(!candidate.passwordless());
    }

    #[test]
    fn legacy_password_takes_precedence_over_the_old_setup_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let legacy = path.with_added_extension("password");
        let hash = crate::auth::hash_password("old password").unwrap();
        fs::write(&legacy, &hash).unwrap();
        assert_eq!(load(&path, "old setup token", true).unwrap().unwrap(), hash);
        // A failed update restores a binary that only reads this file.
        assert_eq!(fs::read_to_string(&legacy).unwrap(), hash);
        assert!(!path.with_added_extension("auth.sqlite3").exists());
        let hash = crate::auth::hash_password("reset during rollback").unwrap();
        fs::write(&legacy, &hash).unwrap();
        assert_eq!(
            load(&path, "old setup token", false).unwrap().unwrap(),
            hash
        );
        assert!(!legacy.exists());
        assert_eq!(load(&path, "", false).unwrap().unwrap(), hash);
    }
}
