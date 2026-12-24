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

pub fn read(path: &Path) -> Result<Option<String>> {
    let file = path.with_added_extension("auth.sqlite3");
    if !file.try_exists()? {
        let legacy = path.with_added_extension("password");
        return legacy
            .try_exists()?
            .then(|| validate(fs::read_to_string(legacy)?))
            .transpose();
    }
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let blob: Option<Vec<u8>> =
        db.query_row("SELECT verifier FROM admin WHERE id=1", [], |row| {
            row.get(0)
        })?;
    blob.map(|data| validate(String::from_utf8(protect(&data, false)?)?))
        .transpose()
}

pub fn initialize(path: &Path, seed: &str) -> Result<Option<String>> {
    let file = path.with_added_extension("auth.sqlite3");
    let mut hash = read(path)?;
    if !file.try_exists()? {
        let migrating = hash.is_some();
        if !migrating && !seed.is_empty() {
            hash = Some(super::hash_password(seed)?);
        }
        let blob = hash
            .as_ref()
            .map(|h| protect(h.as_bytes(), true))
            .transpose()?;
        let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        let db = Connection::open(temp.path())?;
        db.execute(
            "CREATE TABLE admin(id INTEGER PRIMARY KEY CHECK(id=1), verifier BLOB)",
            [],
        )?;
        db.execute("INSERT INTO admin VALUES(1, ?)", [blob])?;
        drop(db);
        temp.persist_noclobber(file)?;
        if migrating {
            fs::remove_file(path.with_added_extension("password"))?;
        }
    }
    Ok(hash)
}

pub fn save(path: &Path, hash: &str) -> Result<()> {
    let db = Connection::open_with_flags(
        path.with_added_extension("auth.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    ensure!(
        db.execute(
            "UPDATE admin SET verifier=? WHERE id=1",
            [protect(hash.as_bytes(), true)?]
        )? == 1,
        "Missing password state"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwordless_is_persistent_and_check_has_no_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        assert_eq!(read(&path).unwrap(), None);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(initialize(&path, "").unwrap(), None);
        assert_eq!(initialize(&path, "late seed").unwrap(), None);
        let db = Connection::open(path.with_added_extension("auth.sqlite3")).unwrap();
        db.execute("DELETE FROM admin", []).unwrap();
        assert!(initialize(&path, "another seed").is_err());
    }

    #[test]
    fn first_password_is_protected_and_only_explicit_writes_change_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let seed = "initial password with symbols!";
        let first = initialize(&path, seed).unwrap().unwrap();
        assert!(first.starts_with("$argon2id$"));
        let bytes = fs::read(path.with_added_extension("auth.sqlite3")).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(seed));
        #[cfg(windows)]
        assert!(!String::from_utf8_lossy(&bytes).contains(&first));
        assert_eq!(initialize(&path, "changed").unwrap().unwrap(), first);
        let replacement = crate::auth::hash_password("new password").unwrap();
        save(&path, &replacement).unwrap();
        assert_eq!(initialize(&path, seed).unwrap().unwrap(), replacement);
    }

    #[test]
    fn legacy_password_takes_precedence_over_the_old_setup_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let legacy = path.with_added_extension("password");
        let hash = crate::auth::hash_password("old password").unwrap();
        fs::write(&legacy, &hash).unwrap();
        assert_eq!(initialize(&path, "old setup token").unwrap().unwrap(), hash);
        assert!(!legacy.exists());
        assert_eq!(initialize(&path, "").unwrap().unwrap(), hash);
    }
}
