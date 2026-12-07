//! Mutation serialization and BOM-aware writes (`core/src/file-mutation.ts`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::util::bom;

type LockMap = parking_lot::Mutex<HashMap<String, Arc<Mutex<()>>>>;

static TRANSACTION_LOCKS: LazyLock<LockMap> = LazyLock::new(Default::default);
static TARGET_LOCKS: LazyLock<LockMap> = LazyLock::new(Default::default);

fn lock_for(map: &LockMap, key: &str) -> Arc<Mutex<()>> {
    map.lock().entry(key.to_string()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

/// `FSUtil.resolve`: realpath when it exists, else the lexical path.
pub fn fs_resolve(path: &Path) -> String {
    let resolved = crate::util::normalize(path);
    oc_util::fs::canonicalize(&resolved).unwrap_or(resolved).to_string_lossy().into_owned()
}

/// Guard for a mutation transaction.
pub struct TransactionGuard {
    _guards: Vec<OwnedMutexGuard<()>>,
}

/// `FileMutation.withLock(paths)`: process-wide keyed mutex over sorted, de-duplicated resolved paths.
pub async fn with_lock(paths: &[PathBuf]) -> TransactionGuard {
    let mut keys: Vec<String> = paths.iter().map(|p| fs_resolve(p)).collect();
    keys.sort();
    keys.dedup();
    let mut guards = Vec::with_capacity(keys.len());
    for key in keys {
        guards.push(lock_for(&TRANSACTION_LOCKS, &key).lock_owned().await);
    }
    TransactionGuard { _guards: guards }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteResult {
    pub target: String,
    pub resource: String,
    pub existed: bool,
}

impl WriteResult {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"operation": "write", "target": self.target, "resource": self.resource, "existed": self.existed})
    }
}

/// Errors from the environment's file operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileError {
    NotFound,
    /// Path exists but is not the expected kind (`directory`, `symlink`, `other`, ...).
    WrongKind(String),
    Failed(String),
    /// `FileMutation.InvalidUtf8Error`: a file that would be rewritten as text is not valid UTF-8 (2.4.1).
    InvalidUtf8,
    /// A machine's own failure (offline, removed): its message is what the model sees, however the tool wrapped it.
    Machine(String),
}

/// `FileMutation.InvalidUtf8Error`'s message.
pub const INVALID_UTF8: &str = "file is not valid UTF-8. It was left unchanged because rewriting it as text would replace every byte that is not UTF-8 with U+FFFD; change it with a tool that preserves its bytes, or convert it to UTF-8 first";

impl FileError {
    pub fn from_io(error: &std::io::Error, path: &Path) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => FileError::NotFound,
            std::io::ErrorKind::IsADirectory => FileError::WrongKind("directory".into()),
            _ => {
                if path.is_dir() {
                    FileError::WrongKind("directory".into())
                } else {
                    FileError::Failed(error.to_string())
                }
            }
        }
    }

    /// `patch.ts errorMessage`.
    pub fn patch_message(&self) -> String {
        match self {
            FileError::NotFound => "file does not exist".into(),
            FileError::WrongKind(kind) if kind == "directory" => "path is a directory".into(),
            FileError::WrongKind(kind) => format!("path is {kind}"),
            FileError::Failed(message) => message.clone(),
            FileError::InvalidUtf8 => INVALID_UTF8.into(),
            FileError::Machine(message) => message.clone(),
        }
    }

    /// From a machine's file call: a machine-level cause says why the machine could not be asked; a refusal the worker
    /// gave keeps its message, as a local failure does.
    pub fn from_machine(error: oc_machine::driver::FileError) -> Self {
        use oc_machine::driver::FileError as Remote;
        match error {
            Remote::NotFound { .. } => FileError::NotFound,
            Remote::WrongKind { actual, .. } => FileError::WrongKind(actual.as_str().into()),
            Remote::Failed { cause: Some(cause), .. } => FileError::Machine(cause.to_string()),
            Remote::Failed { message, .. } => FileError::Failed(message),
        }
    }

    /// The tool failure `leaf` caused by this, when the tool has no message of its own for it: a machine's failure says
    /// why, a local failure gives its message.
    pub fn into_tool_error(self, leaf: impl Into<String>) -> crate::tool::ToolError {
        use crate::tool::{ErrorCause, ToolError};
        match self {
            FileError::Machine(message) => crate::environment::machine_error(leaf, crate::environment::Failed::machine(message)),
            FileError::NotFound | FileError::WrongKind(_) => ToolError::with_cause(leaf, ErrorCause::Error(String::new())),
            FileError::Failed(message) => ToolError::with_cause(leaf, ErrorCause::Error(message)),
            FileError::InvalidUtf8 => ToolError::with_cause(leaf, ErrorCause::Error(INVALID_UTF8.into())),
        }
    }
}

/// `FileAccess.key`: the same path in two environments is two files; this server's keep the resolved path.
pub fn key_of(place: &crate::environment::Place) -> String {
    if place.is_local() {
        fs_resolve(Path::new(&place.absolute))
    } else {
        format!("{}:{}:{}", place.environment.len(), place.environment, place.absolute)
    }
}

/// The mutation lock of one resolved target: its resolved path here, its machine and path on a machine.
pub async fn lock_target(target: &crate::file_access::Target) -> TransactionGuard {
    match &target.machine {
        None => with_lock(std::slice::from_ref(&target.absolute)).await,
        Some(machine) => with_lock_places(&[crate::environment::Place { absolute: target.path(), environment: machine.id.clone() }]).await,
    }
}

/// [`with_lock`] over places that may be on machines (`machines` on).
pub async fn with_lock_places(places: &[crate::environment::Place]) -> TransactionGuard {
    let mut keys: Vec<String> = places.iter().map(key_of).collect();
    keys.sort();
    keys.dedup();
    let mut guards = Vec::with_capacity(keys.len());
    for key in keys {
        guards.push(lock_for(&TRANSACTION_LOCKS, &key).lock_owned().await);
    }
    TransactionGuard { _guards: guards }
}

/// The files of a target's environment (`target.environment.files`): this server's, through the functions here, or a
/// machine's, through its worker.
#[derive(Clone, Copy)]
pub enum Files<'a> {
    Local,
    Machine(&'a crate::environment::MachineEnv),
}

impl<'a> Files<'a> {
    pub fn of(target: &'a crate::file_access::Target) -> Self {
        match &target.machine {
            Some(machine) => Files::Machine(machine),
            None => Files::Local,
        }
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    pub async fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        match self {
            Files::Local => read_bytes(path),
            Files::Machine(machine) => machine.read_all(&Self::text(path)).await.map_err(FileError::from_machine),
        }
    }

    pub async fn read_text(&self, path: &Path) -> Result<bom::Split, FileError> {
        match self {
            Files::Local => read_text(path),
            Files::Machine(_) => Ok(bom::decode_bytes(&self.read_bytes(path).await?)),
        }
    }

    pub async fn read_editable_text(&self, path: &Path) -> Result<bom::Split, FileError> {
        match self {
            Files::Local => read_editable_text(path),
            Files::Machine(_) => {
                let bytes = self.read_bytes(path).await?;
                if std::str::from_utf8(&bytes).is_err() {
                    return Err(FileError::InvalidUtf8);
                }
                Ok(bom::decode_bytes(&bytes))
            }
        }
    }

    /// `FileMutation.write`: whether the file existed, then its new bytes.
    pub async fn write(&self, absolute: &Path, resource: &str, content: &[u8]) -> Result<WriteResult, FileError> {
        match self {
            Files::Local => write(absolute, resource, content).await,
            Files::Machine(machine) => {
                let key = Self::text(absolute);
                let _guard = lock_for(&TARGET_LOCKS, &format!("{}:{}:{key}", machine.id.len(), machine.id)).lock_owned().await;
                let existed = match machine.driver.stat(&key).await {
                    Ok(_) => true,
                    Err(oc_machine::driver::FileError::NotFound { .. }) => false,
                    Err(error) => return Err(FileError::from_machine(error)),
                };
                machine.write_all(&key, content).await.map_err(FileError::from_machine)?;
                Ok(WriteResult { target: key, resource: resource.to_string(), existed })
            }
        }
    }

    /// `FileMutation.writeTextPreservingBom`.
    pub async fn write_text_preserving_bom(&self, absolute: &Path, resource: &str, content: &str) -> Result<WriteResult, FileError> {
        match self {
            Files::Local => write_text_preserving_bom(absolute, resource, content).await,
            Files::Machine(machine) => {
                let key = Self::text(absolute);
                let _guard = lock_for(&TARGET_LOCKS, &format!("{}:{}:{key}", machine.id.len(), machine.id)).lock_owned().await;
                let next = bom::split(content);
                let current = match machine.driver.read(&key, Some((0, 3))).await {
                    Ok((_, bytes)) => Some(bytes),
                    Err(oc_machine::driver::FileError::NotFound { .. }) => None,
                    Err(error) => return Err(FileError::from_machine(error)),
                };
                let keep = current.as_deref().is_some_and(bom::has) || next.bom;
                machine.write_all(&key, bom::join(&next.text, keep).as_bytes()).await.map_err(FileError::from_machine)?;
                Ok(WriteResult { target: key, resource: resource.to_string(), existed: current.is_some() })
            }
        }
    }

    pub async fn remove(&self, path: &Path) -> Result<(), FileError> {
        match self {
            Files::Local => remove(path),
            Files::Machine(machine) => machine.driver.remove(&Self::text(path)).await.map_err(FileError::from_machine),
        }
    }

    /// `files.move`.
    pub async fn rename(&self, from: &Path, to: &Path) -> Result<(), FileError> {
        match self {
            Files::Local => rename(from, to),
            Files::Machine(machine) => machine.driver.rename(&Self::text(from), &Self::text(to)).await.map_err(FileError::from_machine),
        }
    }

    /// Whether the path exists, a final symlink followed (`Environment.exists`).
    pub async fn exists(&self, path: &Path) -> Result<bool, FileError> {
        match self {
            Files::Local => Ok(std::fs::metadata(path).is_ok()),
            Files::Machine(machine) => machine.type_following(&Self::text(path)).await.map(|t| t.is_some()).map_err(FileError::from_machine),
        }
    }
}

/// Read a regular file's bytes (`Environment.files.read`).
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, FileError> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => return Err(FileError::WrongKind("directory".into())),
        Ok(meta) if !meta.is_file() => return Err(FileError::WrongKind("other".into())),
        Ok(_) => {}
        Err(e) => return Err(FileError::from_io(&e, path)),
    }
    std::fs::read(path).map_err(|e| FileError::from_io(&e, path))
}

/// `FileMutation.readText`: decode (keeping BOM) then split.
pub fn read_text(path: &Path) -> Result<bom::Split, FileError> {
    Ok(bom::decode_bytes(&read_bytes(path)?))
}

/// `FileMutation.readEditableText`: read text that will be rewritten. Decoding replaces invalid bytes with U+FFFD,
/// so such files are refused.
pub fn read_editable_text(path: &Path) -> Result<bom::Split, FileError> {
    let bytes = read_bytes(path)?;
    if std::str::from_utf8(&bytes).is_err() {
        return Err(FileError::InvalidUtf8);
    }
    Ok(bom::decode_bytes(&bytes))
}

/// Write bytes creating parent directories.
pub fn write_bytes(path: &Path, content: &[u8]) -> Result<(), FileError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| FileError::Failed(e.to_string()))?;
    }
    std::fs::write(path, content).map_err(|e| FileError::from_io(&e, path))
}

pub fn remove(path: &Path) -> Result<(), FileError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Err(FileError::WrongKind("directory".into())),
        Ok(_) => std::fs::remove_file(path).map_err(|e| FileError::from_io(&e, path)),
        Err(e) => Err(FileError::from_io(&e, path)),
    }
}

/// `Environment.files.move`: renames `from` to `to`, or into `to` when it is a directory. Symlinks are not followed.
pub fn rename(from: &Path, to: &Path) -> Result<(), FileError> {
    std::fs::symlink_metadata(from).map_err(|e| FileError::from_io(&e, from))?;
    let destination = match std::fs::symlink_metadata(to) {
        Ok(meta) if meta.is_dir() => to.join(from.file_name().unwrap_or_default()),
        _ => to.to_path_buf(),
    };
    std::fs::rename(from, destination).map_err(|e| FileError::from_io(&e, from))
}

/// `FileMutation.syncTextBom`.
pub fn sync_text_bom(path: &Path, bom_wanted: bool) -> Result<String, FileError> {
    let (text, bytes) = bom::sync_bytes(&read_bytes(path)?, bom_wanted);
    if let Some(bytes) = bytes {
        write_bytes(path, &bytes)?;
    }
    Ok(text)
}

/// `FileMutation.write`.
pub async fn write(absolute: &Path, resource: &str, content: &[u8]) -> Result<WriteResult, FileError> {
    let key = absolute.to_string_lossy().into_owned();
    let _guard = lock_for(&TARGET_LOCKS, &key).lock_owned().await;
    let existed = std::fs::metadata(absolute).is_ok();
    write_bytes(absolute, content)?;
    Ok(WriteResult { target: key, resource: resource.to_string(), existed })
}

/// `FileMutation.writeTextPreservingBom`.
pub async fn write_text_preserving_bom(absolute: &Path, resource: &str, content: &str) -> Result<WriteResult, FileError> {
    let key = absolute.to_string_lossy().into_owned();
    let _guard = lock_for(&TARGET_LOCKS, &key).lock_owned().await;
    let next = bom::split(content);
    let current: Option<Vec<u8>> = match std::fs::File::open(absolute) {
        Ok(mut file) => {
            use std::io::Read;
            if std::fs::metadata(absolute).map(|m| m.is_dir()).unwrap_or(false) {
                return Err(FileError::WrongKind("directory".into()));
            }
            let mut buffer = [0u8; 3];
            let mut read = 0;
            while read < 3 {
                match file.read(&mut buffer[read..]) {
                    Ok(0) => break,
                    Ok(n) => read += n,
                    Err(e) => return Err(FileError::from_io(&e, absolute)),
                }
            }
            Some(buffer[..read].to_vec())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(FileError::from_io(&e, absolute)),
    };
    let keep = current.as_deref().is_some_and(bom::has) || next.bom;
    write_bytes(absolute, bom::join(&next.text, keep).as_bytes())?;
    Ok(WriteResult { target: key, resource: resource.to_string(), existed: current.is_some() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preserves_existing_bom() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b.txt");
        let r = write_text_preserving_bom(&file, "a/b.txt", "hello").await.unwrap();
        assert!(!r.existed);
        std::fs::write(&file, "\u{FEFF}old").unwrap();
        let r = write_text_preserving_bom(&file, "a/b.txt", "new").await.unwrap();
        assert!(r.existed);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "\u{FEFF}new");
        let text = read_text(&file).unwrap();
        assert!(text.bom);
        assert_eq!(text.text, "new");
    }

    #[tokio::test]
    async fn locks_are_reentrant_free() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("x");
        let g = with_lock(&[a.clone(), a.clone()]).await;
        drop(g);
        let _g = with_lock(&[a]).await;
    }
}
