//! Keep credentials independent of the disposable history archive. A NULL
//! verifier is an initialized, passwordless monitor. A missing row is an error.
use anyhow::{Result, ensure};
use argon2::PasswordHash;
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};

#[cfg(windows)]
fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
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

pub fn check(path: &Path) -> Result<()> {
    read(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(())
}

fn read(path: &Path, flags: OpenFlags) -> Result<Option<String>> {
    let file = path.with_added_extension("auth.sqlite3");
    if !file.try_exists()? {
        let legacy = path.with_added_extension("password");
        return legacy
            .try_exists()?
            .then(|| validate(fs::read_to_string(legacy)?))
            .transpose();
    }
    // Startup allows SQLite to recover an interrupted transaction. A check
    // must never create a database or modify an existing one.
    let db = Connection::open_with_flags(file, flags)?;
    let blob: Option<Vec<u8>> =
        db.query_row("SELECT verifier FROM admin WHERE id=1", [], |row| {
            row.get(0)
        })?;
    blob.map(|data| validate(String::from_utf8(protect(&data, false)?)?))
        .transpose()
}

pub fn initialize(path: &Path, seed: &str, updating: bool) -> Result<Option<String>> {
    let mut hash = read(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if !path.with_added_extension("auth.sqlite3").try_exists()? {
        if hash.is_none() && !seed.is_empty() {
            hash = Some(super::hash_password(seed)?);
        }
        // A restored older binary can still create or change a password.
        // Publish no database (even a NULL row) before update readiness.
        if !updating {
            write(path, hash.as_deref(), false)?;
        }
    }
    Ok(hash)
}

// This dedicated database contains exactly one row. Replace it atomically
// on an authorized reset, even if DPAPI cannot read the previous verifier.
pub(super) fn write(path: &Path, hash: Option<&str>, replace: bool) -> Result<()> {
    let file = path.with_added_extension("auth.sqlite3");
    let blob = hash.map(|h| protect(h.as_bytes(), true)).transpose()?;
    let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let db = Connection::open(temp.path())?;
    db.execute(
        "CREATE TABLE admin(id INTEGER PRIMARY KEY CHECK(id=1), verifier BLOB)",
        [],
    )?;
    db.execute("INSERT INTO admin VALUES(1, ?)", [blob])?;
    drop(db);
    if replace {
        temp.persist(file)?;
    } else {
        temp.persist_noclobber(file)?;
    }
    if hash.is_some() {
        let legacy = path.with_added_extension("password");
        if let Err(e) = fs::remove_file(legacy)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            crate::log::record(
                path.parent().unwrap(),
                "Could not remove legacy password file",
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwordless_is_persistent_and_check_has_no_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        check(&path).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(initialize(&path, "", false).unwrap(), None);
        assert_eq!(initialize(&path, "late seed", false).unwrap(), None);
        let db = Connection::open(path.with_added_extension("auth.sqlite3")).unwrap();
        db.execute("DELETE FROM admin", []).unwrap();
        assert!(initialize(&path, "another seed", false).is_err());
    }

    #[test]
    fn first_password_is_protected_and_only_explicit_writes_change_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let seed = "initial password with symbols!";
        let first = initialize(&path, seed, false).unwrap().unwrap();
        assert!(first.starts_with("$argon2id$"));
        let bytes = fs::read(path.with_added_extension("auth.sqlite3")).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(seed));
        #[cfg(windows)]
        assert!(!String::from_utf8_lossy(&bytes).contains(&first));
        assert_eq!(initialize(&path, "changed", false).unwrap().unwrap(), first);
        let replacement = crate::auth::hash_password("new password").unwrap();
        write(&path, Some(&replacement), true).unwrap();
        assert_eq!(
            initialize(&path, seed, false).unwrap().unwrap(),
            replacement
        );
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
        let retry = crate::auth::Auth::load(&path, seed, true);
        retry.finish_migration(&path);
        assert_eq!(initialize(&path, seed, false).unwrap(), Some(hash));
    }

    #[test]
    fn passwordless_update_records_initialization_on_readiness() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let candidate = crate::auth::Auth::load(&path, "", true);
        assert!(candidate.passwordless());
        assert!(!path.with_added_extension("auth.sqlite3").exists());
        candidate.finish_migration(&path);
        assert_eq!(initialize(&path, "late seed", false).unwrap(), None);
    }

    #[test]
    fn legacy_password_takes_precedence_over_the_old_setup_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let legacy = path.with_added_extension("password");
        let hash = crate::auth::hash_password("old password").unwrap();
        fs::write(&legacy, &hash).unwrap();
        assert_eq!(
            initialize(&path, "old setup token", true).unwrap().unwrap(),
            hash
        );
        // A failed update restores a binary that only reads this file.
        assert_eq!(fs::read_to_string(&legacy).unwrap(), hash);
        assert!(!path.with_added_extension("auth.sqlite3").exists());
        let hash = crate::auth::hash_password("reset during rollback").unwrap();
        fs::write(&legacy, &hash).unwrap();
        assert_eq!(
            initialize(&path, "old setup token", false)
                .unwrap()
                .unwrap(),
            hash
        );
        assert!(!legacy.exists());
        assert_eq!(initialize(&path, "", false).unwrap().unwrap(), hash);
    }
}
