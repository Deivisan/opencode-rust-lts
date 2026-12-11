//! The file side of 2.4.5's blob migrations (`20261130201611_blob_catalog`, `20261202041631_blob_hash`,
//! `20261202051500_blob_hash_cleanup`): before `blob_v2` the store kept each blob as a file named by its ID, with no
//! row. The catalog migration gives each such file a row, the hash migration names every file by the SHA-256 of its
//! bytes (rows with the same bytes end on one file), and the cleanup removes the old names once that has committed.

use std::io::Read;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

/// `BlobStore.DIRECTORY`, under the data folder.
pub const DIRECTORY: &str = "blobs";

/// `Blob.ID`: `^blob_[0-9a-f]{12}[0-9A-Za-z]{14}$`.
pub fn is_id(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("blob_") else { return false };
    rest.len() == 26
        && rest.as_bytes()[..12].iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        && rest.as_bytes()[12..].iter().all(u8::is_ascii_alphanumeric)
}

/// `adoptLegacyBlobs`: a row per old `blob_*` file, its type read from its first 64 bytes as on a new write, its
/// times the file's mtime. A file that can't be read is left as it is rather than holding up the upgrade.
pub fn adopt_legacy_blobs(c: &Connection, directory: &Path) -> anyhow::Result<()> {
    let Ok(entries) = std::fs::read_dir(directory) else { return Ok(()) };
    let mut names: Vec<String> =
        entries.filter_map(|e| e.ok()).filter_map(|e| e.file_name().into_string().ok()).filter(|n| is_id(n)).collect();
    names.sort();
    for id in names {
        match legacy_row(&directory.join(&id)) {
            Ok((mime, size, time)) => {
                c.execute(
                    "INSERT OR IGNORE INTO blob_v2 (id, mime, bytes, time_created, time_updated) VALUES (?, ?, ?, ?, ?)",
                    params![id, mime, size, time, time],
                )?;
            }
            Err(cause) => tracing::warn!(id, %cause, "skipped an old blob file that could not be read"),
        }
    }
    Ok(())
}

fn legacy_row(file: &Path) -> std::io::Result<(String, i64, i64)> {
    let handle = std::fs::File::open(file)?;
    let info = std::fs::metadata(file)?;
    let mut head = Vec::with_capacity(64);
    (&handle).take(64).read_to_end(&mut head)?;
    let mime = oc_util::media_type::detect_media_type(&head).unwrap_or("application/octet-stream").to_string();
    let mtime = info
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as f64 / 1e6)
        .unwrap_or_else(|e| -(e.duration().as_nanos() as f64 / 1e6));
    Ok((mime, info.len() as i64, mtime.round() as i64))
}

/// A row the hash migration carried over, and the hash its file is linked to.
#[derive(Debug, Clone)]
pub struct Hashed {
    pub id: String,
    pub hash: String,
}

/// The SHA-256 of a file's bytes, as lowercase hex.
pub fn hash_file(file: &Path) -> std::io::Result<String> {
    let mut handle = std::fs::File::open(file)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = handle.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

/// Whether a failed file read is one a retry on the next start can fix: upstream's `transient` set
/// (`EBUSY`, `EAGAIN`, `EMFILE`, `ENFILE`). `WouldBlock` is `EAGAIN`; on Unix the other three are the raw
/// codes 16 (`EBUSY`), 23 (`ENFILE`) and 24 (`EMFILE`), and on Windows Node surfaces a sharing or lock
/// violation (32/33) as `EBUSY`.
pub fn is_transient_read_error(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }
    #[cfg(unix)]
    if matches!(error.raw_os_error(), Some(16 | 23 | 24)) {
        return true;
    }
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(32 | 33)) {
        return true;
    }
    false
}

/// The middle of `20261202041631_blob_hash`: every `blob_v2` row whose file can be read is copied into
/// `__new_blob_v2` with its file's hash. A lock or a full file table clears up on its own, so those fail the
/// migration, which rolls back and runs again next start. Retrying can't fix any other error (a missing or
/// permanently unreadable file), so that row isn't carried over rather than keeping the server from starting.
pub fn hash_rows(c: &Connection, directory: Option<&Path>) -> anyhow::Result<Vec<Hashed>> {
    hash_rows_with(c, directory, hash_file)
}

fn hash_rows_with(
    c: &Connection,
    directory: Option<&Path>,
    hash_of: fn(&Path) -> std::io::Result<String>,
) -> anyhow::Result<Vec<Hashed>> {
    let ids: Vec<String> = c.prepare("SELECT id FROM blob_v2")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut hashed = Vec::new();
    for id in ids {
        let result = match directory {
            Some(dir) => hash_of(&dir.join(&id)),
            None => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no data folder")),
        };
        match result {
            Ok(hash) => hashed.push(Hashed { id, hash }),
            Err(cause) if is_transient_read_error(&cause) => {
                tracing::warn!(
                    id,
                    %cause,
                    "a blob whose file could not be read transiently; the hash migration will retry on the next start"
                );
                anyhow::bail!("could not read the file of blob {id} to hash it: {cause}");
            }
            Err(cause) => tracing::warn!(id, %cause, "dropped a blob whose file could not be read"),
        }
    }
    for row in &hashed {
        c.execute(
            "INSERT INTO __new_blob_v2 (id, session_id, hash, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated)
             SELECT id, session_id, ?, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated
             FROM blob_v2 WHERE id = ?",
            params![row.hash, row.id],
        )?;
    }
    Ok(hashed)
}

/// The end of `20261202041631_blob_hash`: each old file is linked, not moved, to its hash, so a rerun after a failed
/// commit still finds every old file; the cleanup migration removes them. Rows with the same bytes end on one file.
pub fn link_hashed(directory: &Path, hashed: &[Hashed]) -> anyhow::Result<()> {
    for row in hashed {
        link_once(&directory.join(&row.id), &directory.join(&row.hash))?;
    }
    Ok(())
}

/// `linkOnce`: a file system without hard links gets a copy instead, renamed into place so the hash file only
/// appears whole.
pub fn link_once(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => {
            let base = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut part: PathBuf = to.as_os_str().to_owned().into();
            part.as_mut_os_string().push(format!(".{base}.part"));
            std::fs::copy(from, &part)?;
            std::fs::rename(&part, to)
        }
    }
}

/// `20261202051500_blob_hash_cleanup`: removes the files the hash migration linked to their hash, once that has
/// committed. Safe to rerun.
pub fn remove_old_names(c: &Connection, directory: &Path) -> anyhow::Result<()> {
    let ids: Vec<String> = c.prepare("SELECT id FROM blob_v2")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for id in ids {
        match std::fs::remove_file(directory.join(&id)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn catalog() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE blob_v2 (id TEXT PRIMARY KEY, session_id TEXT, mime TEXT NOT NULL, bytes INTEGER NOT NULL, \
             name TEXT, width INTEGER, height INTEGER, duration_ms INTEGER, metadata TEXT, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL); \
             CREATE TABLE __new_blob_v2 (id TEXT PRIMARY KEY, session_id TEXT, hash TEXT NOT NULL, mime TEXT NOT NULL, \
             bytes INTEGER NOT NULL, name TEXT, width INTEGER, height INTEGER, duration_ms INTEGER, metadata TEXT, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL); \
             INSERT INTO blob_v2 (id, mime, bytes, time_created, time_updated) VALUES \
             ('blob_kept', 'image/png', 24, 0, 0), ('blob_locked', 'image/png', 24, 0, 0)",
        )
        .unwrap();
        c
    }

    /// Upstream's `transient` set: 16 `EBUSY`, 11 `EAGAIN`, 24 `EMFILE`, 23 `ENFILE` — and nothing else
    /// (2 `ENOENT`, 13 `EACCES` and 40 `ELOOP` are here to stay).
    #[test]
    fn only_transient_read_errors_are_retried() {
        for code in [16, 11, 24, 23] {
            assert!(is_transient_read_error(&std::io::Error::from_raw_os_error(code)), "code {code}");
        }
        assert!(is_transient_read_error(&std::io::Error::new(std::io::ErrorKind::WouldBlock, "again")));
        for code in [2, 13, 40] {
            assert!(!is_transient_read_error(&std::io::Error::from_raw_os_error(code)), "code {code}");
        }
    }

    /// "the upgrade waits for a blob another process has locked, and hashes it on the next run" (2.5.1):
    /// upstream holds the file in PowerShell on Windows, where another process can lock it against reads;
    /// Linux `open` has no such lock to fail with `EBUSY`, so the read is injected instead. The migration
    /// fails before anything is carried over, and the next run hashes the blob once it can be read.
    #[test]
    fn a_transient_read_error_fails_the_hash_migration_so_the_next_start_retries_it() {
        let c = catalog();
        let dir = tempfile::tempdir().unwrap();
        let locked = |file: &Path| -> std::io::Result<String> {
            // 16 is `EBUSY` on Linux.
            if file.ends_with("blob_locked") {
                Err(std::io::Error::from_raw_os_error(16))
            } else {
                Ok("hash".to_string())
            }
        };
        let failed = hash_rows_with(&c, Some(dir.path()), locked);
        assert!(failed.is_err(), "expected the locked blob to fail the migration, got {failed:?}");
        let carried_over: i64 = c.query_row("SELECT count(*) FROM __new_blob_v2", [], |r| r.get(0)).unwrap();
        assert_eq!(carried_over, 0);
        let still_there: i64 = c.query_row("SELECT count(*) FROM blob_v2", [], |r| r.get(0)).unwrap();
        assert_eq!(still_there, 2);

        let hashed = hash_rows_with(&c, Some(dir.path()), |_| Ok("hash".to_string())).unwrap();
        assert_eq!(hashed.len(), 2);
        let carried_over: i64 = c.query_row("SELECT count(*) FROM __new_blob_v2", [], |r| r.get(0)).unwrap();
        assert_eq!(carried_over, 2);
    }
}
