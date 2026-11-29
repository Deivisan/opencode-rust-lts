//! Server-local file IO of the browser tools (plugin-browser/src/files.ts): upload paths are read on the
//! server and sent as bytes; captures and downloads come back as bytes and are saved to temporary files.

use std::io::Read;
use std::path::{Path, PathBuf};

use oc_tools::ToolError;
use oc_tools::tool::ErrorCause;

use super::MAX_FILE_BYTES;

/// `Browser.File`: bytes crossing the RPC (base64 on the wire).
#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// An error with Node's `code`, so the failure text can prefix it like `failure` does.
struct NodeError {
    message: String,
    code: Option<String>,
}

impl NodeError {
    fn plain(message: impl Into<String>) -> Self {
        NodeError { message: message.into(), code: None }
    }

    /// A Node `fs` error: `<CODE>: <description>, <syscall> '<path>'`.
    fn fs(error: &std::io::Error, syscall: &str, path: Option<&Path>) -> Self {
        let (code, description) = errno(error);
        let target = path.map(|p| format!(" '{}'", p.display())).unwrap_or_default();
        NodeError { message: format!("{code}: {description}, {syscall}{target}"), code: Some(code.to_string()) }
    }
}

/// Node's error code and libuv description of an IO error.
pub(crate) fn errno(error: &std::io::Error) -> (&'static str, &'static str) {
    let code = error.raw_os_error().unwrap_or(0);
    #[cfg(unix)]
    {
        let known = match code {
            libc_codes::ENOENT => Some(("ENOENT", "no such file or directory")),
            libc_codes::EACCES => Some(("EACCES", "permission denied")),
            libc_codes::EPERM => Some(("EPERM", "operation not permitted")),
            libc_codes::ENOTDIR => Some(("ENOTDIR", "not a directory")),
            libc_codes::EISDIR => Some(("EISDIR", "illegal operation on a directory")),
            libc_codes::ELOOP => Some(("ELOOP", "too many symbolic links encountered")),
            libc_codes::ENAMETOOLONG => Some(("ENAMETOOLONG", "name too long")),
            libc_codes::EMFILE => Some(("EMFILE", "too many open files")),
            libc_codes::EEXIST => Some(("EEXIST", "file already exists")),
            libc_codes::ENOSPC => Some(("ENOSPC", "no space left on device")),
            libc_codes::EROFS => Some(("EROFS", "read-only file system")),
            libc_codes::EIO => Some(("EIO", "i/o error")),
            libc_codes::ECONNREFUSED => Some(("ECONNREFUSED", "connection refused")),
            libc_codes::ECONNRESET => Some(("ECONNRESET", "connection reset by peer")),
            libc_codes::EPIPE => Some(("EPIPE", "broken pipe")),
            libc_codes::ETIMEDOUT => Some(("ETIMEDOUT", "connection timed out")),
            libc_codes::EHOSTUNREACH => Some(("EHOSTUNREACH", "host is unreachable")),
            libc_codes::ENETUNREACH => Some(("ENETUNREACH", "network is unreachable")),
            libc_codes::EADDRNOTAVAIL => Some(("EADDRNOTAVAIL", "address not available")),
            libc_codes::EADDRINUSE => Some(("EADDRINUSE", "address already in use")),
            _ => None,
        };
        if let Some(known) = known {
            return known;
        }
    }
    let _ = code;
    match error.kind() {
        std::io::ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        std::io::ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        std::io::ErrorKind::ConnectionRefused => ("ECONNREFUSED", "connection refused"),
        std::io::ErrorKind::ConnectionReset => ("ECONNRESET", "connection reset by peer"),
        std::io::ErrorKind::BrokenPipe => ("EPIPE", "broken pipe"),
        std::io::ErrorKind::TimedOut => ("ETIMEDOUT", "connection timed out"),
        _ => ("EIO", "i/o error"),
    }
}

/// Linux errno values (the platforms ocd ships on share them except where noted by libc).
#[cfg(unix)]
#[allow(dead_code)]
mod libc_codes {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const EIO: i32 = 5;
    pub const EACCES: i32 = 13;
    pub const EEXIST: i32 = 17;
    pub const ENOTDIR: i32 = 20;
    pub const EISDIR: i32 = 21;
    pub const EMFILE: i32 = 24;
    pub const ENOSPC: i32 = 28;
    pub const EROFS: i32 = 30;
    pub const EPIPE: i32 = 32;
    #[cfg(target_os = "linux")]
    pub const ENAMETOOLONG: i32 = 36;
    #[cfg(not(target_os = "linux"))]
    pub const ENAMETOOLONG: i32 = 63;
    #[cfg(target_os = "linux")]
    pub const ELOOP: i32 = 40;
    #[cfg(not(target_os = "linux"))]
    pub const ELOOP: i32 = 62;
    #[cfg(target_os = "linux")]
    pub const EADDRINUSE: i32 = 98;
    #[cfg(not(target_os = "linux"))]
    pub const EADDRINUSE: i32 = 48;
    #[cfg(target_os = "linux")]
    pub const EADDRNOTAVAIL: i32 = 99;
    #[cfg(not(target_os = "linux"))]
    pub const EADDRNOTAVAIL: i32 = 49;
    #[cfg(target_os = "linux")]
    pub const ENETUNREACH: i32 = 101;
    #[cfg(not(target_os = "linux"))]
    pub const ENETUNREACH: i32 = 51;
    #[cfg(target_os = "linux")]
    pub const ECONNRESET: i32 = 104;
    #[cfg(not(target_os = "linux"))]
    pub const ECONNRESET: i32 = 54;
    #[cfg(target_os = "linux")]
    pub const ETIMEDOUT: i32 = 110;
    #[cfg(not(target_os = "linux"))]
    pub const ETIMEDOUT: i32 = 60;
    #[cfg(target_os = "linux")]
    pub const ECONNREFUSED: i32 = 111;
    #[cfg(not(target_os = "linux"))]
    pub const ECONNREFUSED: i32 = 61;
    #[cfg(target_os = "linux")]
    pub const EHOSTUNREACH: i32 = 113;
    #[cfg(not(target_os = "linux"))]
    pub const EHOSTUNREACH: i32 = 65;
}

/// `BrowserFiles.read`: reads the authorized physical upload paths, at most 5 MiB in total. Each file keeps the
/// display name of the path the agent gave (`names`).
pub fn read(paths: &[PathBuf], names: &[PathBuf]) -> Result<Vec<File>, ToolError> {
    let mut files = Vec::with_capacity(paths.len());
    let mut remaining = MAX_FILE_BYTES as u64;
    for (index, input) in paths.iter().enumerate() {
        let name = node_basename(names.get(index).unwrap_or(input));
        let file = read_one(input, name, &mut remaining).map_err(|e| failure("read", e))?;
        files.push(file);
    }
    Ok(files)
}

fn read_one(path: &Path, name: String, remaining: &mut u64) -> Result<File, NodeError> {
    let regular = || NodeError::plain("Upload paths must name regular files.");
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        // Windows refuses to open a directory as a file; libuv opens it, and `fstat` then finds the directory.
        Err(_) if cfg!(windows) && path.is_dir() => return Err(regular()),
        Err(e) => return Err(NodeError::fs(&e, "open", Some(path))),
    };
    let stat = file.metadata().map_err(|e| NodeError::fs(&e, "fstat", None))?;
    if !stat.is_file() {
        return Err(regular());
    }
    if stat.len() > *remaining {
        return Err(NodeError::plain("The selected upload files exceed 5 MiB in total."));
    }
    let mut data = vec![0u8; stat.len() as usize];
    let mut offset = 0;
    while offset < data.len() {
        let read = file.read(&mut data[offset..]).map_err(|e| NodeError::fs(&e, "read", None))?;
        if read == 0 {
            return Err(NodeError::plain("The upload file changed while it was being read."));
        }
        offset += read;
    }
    *remaining -= data.len() as u64;
    Ok(File { id: format!("file_{}", uuid::Uuid::new_v4()), mime: mime(&extname(&name).to_lowercase()).to_string(), name, data })
}

/// `path.basename` of a server path.
fn node_basename(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        return text.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or_default().to_string();
    }
    basename(&text).to_string()
}

/// `BrowserFiles.uploadPath`: an upload path as the server resolves it, `~` included.
pub fn upload_path(directory: &Path, input: &str, home: &Path) -> PathBuf {
    oc_tools::file_access::resolve_path(directory, input, home)
}

/// `BrowserFiles.physical`: each upload path with its links resolved.
pub fn physical(paths: &[PathBuf]) -> Result<Vec<PathBuf>, ToolError> {
    paths
        .iter()
        .map(|path| std::fs::canonicalize(path).map(strip_verbatim).map_err(|e| failure("read", NodeError::fs(&e, "realpath", Some(path)))))
        .collect()
}

/// `realpath` without Windows' `\\?\` prefix.
pub(crate) fn strip_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// `BrowserFiles.authorize`: the read or edit permission for server paths, with `external_directory` first for the ones
/// outside the workspace and project, as core's `FileAccess` names its lexical resources.
pub async fn authorize(ctx: &oc_tools::ToolContext, action: &str, paths: &[PathBuf]) -> Result<(), ToolError> {
    use oc_tools::util::{contains, relative};
    if ctx.workspace_id.is_some() {
        return Err(ToolError::new("Browser file transfers require a server-local workspace."));
    }
    let directory = &ctx.directory;
    let project = &ctx.worktree;
    let root = project.parent().is_none();
    let outside: Vec<&PathBuf> = paths.iter().filter(|file| !contains(directory, file) && (root || !contains(project, file))).collect();
    let slashes = |path: String| path.replace('\\', "/");
    let metadata = || {
        let listed: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        oc_tools::tool::meta(vec![("input", serde_json::json!({ "paths": listed }))])
    };
    if !outside.is_empty() {
        let mut resources: Vec<String> = Vec::new();
        for file in &outside {
            let parent = oc_tools::util::dirname(file);
            let resource = slashes(parent.join("*").display().to_string());
            if !resources.contains(&resource) {
                resources.push(resource);
            }
        }
        let request = ctx.permission("external_directory", resources, Some(vec![]), Some(metadata()));
        ctx.host.ask_permission(request).await.map_err(permission_error)?;
    }
    let resources: Vec<String> = paths
        .iter()
        .map(|file| {
            if outside.contains(&file) {
                slashes(file.display().to_string())
            } else {
                let rel = relative(directory, file);
                slashes(if rel.is_empty() { ".".into() } else { rel })
            }
        })
        .collect();
    let save = if !outside.is_empty() || resources.iter().any(|r| r.contains(['*', '?'])) { vec![] } else { resources.clone() };
    let request = ctx.permission(action, resources, Some(save), Some(metadata()));
    ctx.host.ask_permission(request).await.map_err(permission_error)
}

/// The plugin context's `permission.assert`: a rejection with a reason is a tool failure, a plain one a defect.
pub(crate) fn permission_error(error: oc_tools::host::PermissionError) -> ToolError {
    use oc_tools::host::PermissionError;
    match error {
        PermissionError::Blocked { message } => ToolError::with_cause(message.clone(), ErrorCause::PermissionRejected(message)),
        PermissionError::Corrected { feedback } => ToolError::with_cause(feedback.clone(), ErrorCause::PermissionRejected(feedback)),
        other => other.into_tool_error(String::new()),
    }
}

/// A tool failure with a code (`metadata.code`) the caller reads apart from its message.
pub(crate) fn coded(error: ToolError, code: &str) -> ToolError {
    error.with_metadata(oc_tools::tool::meta(vec![("code", serde_json::json!(code))]))
}

/// What `BrowserFiles.entry` decides about a path from its text alone.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// Text that is no path.
    Unresolved,
    /// A path that leaves the workspace, or a `file:` address of another host.
    Outside { absolute: PathBuf },
    /// A name the desktop cannot open.
    Invalid { absolute: PathBuf },
    /// The entry relative to the workspace, with forward slashes.
    Inside { absolute: PathBuf, entry: String },
}

/// `BrowserFiles.entry`: the workspace entry a path or `file:` address names, decided from its text alone: the address
/// and its percent-encoding decoded, a line suffix dropped, `.` and `..` resolved. `None` for an address that is no
/// file.
pub fn entry(path: &str, directory: &Path) -> Option<Entry> {
    use oc_tools::util::{contains, relative, resolve};
    let value = super::tools::js_trim(path);
    let file = value.len() >= 5 && value[..5].eq_ignore_ascii_case("file:");
    if address(value) && !file {
        return None;
    }
    let Some(local) = local_path(value, file) else { return Some(Entry::Unresolved) };
    if local.is_empty() {
        return Some(Entry::Outside { absolute: PathBuf::from(value) });
    }
    static LINE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)(?:#L[0-9]+(?:C[0-9]+)?(?:-L?[0-9]+(?:C[0-9]+)?)?|:[0-9]+(?::[0-9]+)?(?:-[0-9]+(?::[0-9]+)?)?:?)$").expect("valid regex")
    });
    let plain = LINE.replace(&local, "");
    let absolute = resolve(directory, &oc_tools::file_access::windows_path(&plain));
    if !contains(directory, &absolute) {
        return Some(Entry::Outside { absolute });
    }
    let name = relative(directory, &absolute).replace('\\', "/");
    if !name.is_empty() && !super::preview::preview_path(&name, cfg!(windows)) {
        return Some(Entry::Invalid { absolute });
    }
    Some(Entry::Inside { absolute, entry: name })
}

/// A `file:` address as a local path, with forward slashes: empty for one that names another host, `None` for text
/// that is no address or path at all.
fn local_path(value: &str, file: bool) -> Option<String> {
    if !file {
        return Some(value.replace('\\', "/"));
    }
    let url = url::Url::parse(value).ok()?;
    if url.host_str().is_some_and(|h| !h.is_empty()) {
        return Some(String::new());
    }
    file_url_to_path(&url).map(|p| p.replace('\\', "/"))
}

/// Node's `fileURLToPath` for a URL without a host.
fn file_url_to_path(url: &url::Url) -> Option<String> {
    let pathname = url.path();
    let lower = pathname.to_ascii_lowercase();
    if cfg!(windows) {
        if lower.contains("%2f") || lower.contains("%5c") {
            return None;
        }
        let decoded = percent_encoding::percent_decode_str(pathname).decode_utf8().ok()?.replace('/', "\\");
        let bytes = decoded.as_bytes();
        // `\\C:\x` → `C:\x`; a path without a drive letter is invalid.
        if bytes.len() < 3 || !bytes[1].is_ascii_alphabetic() || bytes[2] != b':' {
            return None;
        }
        return Some(decoded[1..].to_string());
    }
    if lower.contains("%2f") {
        return None;
    }
    Some(String::from_utf8_lossy(&percent_encoding::percent_decode_str(pathname).collect::<Vec<u8>>()).into_owned())
}

/// `BrowserFiles.address`: whether a preview path is an address with a scheme, such as https:, skill: or file:. A drive
/// letter is no scheme.
pub fn address(path: &str) -> bool {
    static SCHEME: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)^[a-z][a-z0-9+.-]+:").expect("valid regex"));
    SCHEME.is_match(super::tools::js_trim(path))
}

/// Where `BrowserFiles.locate` found a path.
#[derive(Debug, Clone, PartialEq)]
pub struct Located {
    pub absolute: PathBuf,
    pub found: bool,
    pub directory: bool,
    pub outside: bool,
    pub invalid: bool,
}

/// `BrowserFiles.locate`: resolves and authorizes the exact entry (`approve` asks for each name it reads). A missing
/// path never triggers a search of unapproved directories.
pub async fn locate<F, Fut>(path: &str, directory: &Path, approve: F) -> Result<Option<Located>, ToolError>
where
    F: Fn(PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<(), ToolError>>,
{
    let Some(resolved) = entry(path, directory) else { return Ok(None) };
    let invalid = || {
        coded(ToolError::new("This path does not resolve to a file inside the workspace."), "unresolved_path")
    };
    let missing = |absolute: PathBuf| Located { absolute, found: false, directory: false, outside: false, invalid: false };
    let absolute = match resolved {
        Entry::Unresolved => return Err(invalid()),
        // Outside and invalid names are refused lexically, without querying the filesystem or prompting to read them.
        Entry::Outside { absolute } => return Ok(Some(Located { outside: true, ..missing(absolute) })),
        Entry::Invalid { absolute } => return Ok(Some(Located { invalid: true, ..missing(absolute) })),
        Entry::Inside { absolute, .. } => absolute,
    };
    approve(absolute.clone()).await?;
    let target = match workspace_target(&absolute, &[directory.to_path_buf()]) {
        Ok(target) => target,
        Err(e) if matches!(errno(&e).0, "ENOENT" | "ENOTDIR") => return Ok(Some(missing(absolute))),
        Err(_) => return Err(invalid()),
    };
    let Some(target) = target else { return Ok(Some(Located { outside: true, ..missing(absolute) })) };
    // The physical file, named under the workspace as the session spells it: a workspace reached through a symlink
    // (macOS's /var is /private/var) keeps its own path, and only a link inside it to another entry needs approval.
    let root = std::fs::canonicalize(directory).map(strip_verbatim).map_err(|_| invalid())?;
    let physical = oc_tools::util::resolve(directory, &oc_tools::util::relative(&root, &target));
    if physical != absolute {
        approve(physical.clone()).await?;
    }
    let info = std::fs::metadata(&target).map_err(|_| invalid())?;
    Ok(Some(Located { absolute: physical, found: info.is_file(), directory: info.is_dir(), outside: false, invalid: false }))
}

/// `workspaceTarget`: the physical file when both the name and its resolved target are within the same workspace
/// root. Physical names compare exactly, even on Windows: individual NTFS directories can be case sensitive.
pub fn workspace_target(file: &Path, roots: &[PathBuf]) -> std::io::Result<Option<PathBuf>> {
    let candidates: Vec<&PathBuf> = roots
        .iter()
        .filter(|root| {
            let child = oc_tools::util::relative(root, file);
            child != ".." && !child.starts_with(&format!("..{}", std::path::MAIN_SEPARATOR)) && !Path::new(&child).is_absolute()
        })
        .collect();
    if candidates.is_empty() {
        return Ok(None);
    }
    let target = strip_verbatim(std::fs::canonicalize(file)?);
    let mut directories = Vec::with_capacity(candidates.len());
    for root in candidates {
        directories.push(strip_verbatim(std::fs::canonicalize(root)?));
    }
    Ok(directories.iter().any(|root| target.starts_with(root)).then_some(target))
}

fn mime(extension: &str) -> &'static str {
    match extension {
        ".txt" => "text/plain",
        ".csv" => "text/csv",
        ".json" => "application/json",
        ".html" => "text/html",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".svg" => "image/svg+xml",
        ".pdf" => "application/pdf",
        ".zip" => "application/zip",
        ".gz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

/// Node's `path.basename` (POSIX).
pub fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// Node's `path.extname` (POSIX), ported from its scan so `..x` is `.x` and `.bashrc` has none.
pub fn extname(path: &str) -> &str {
    let bytes = path.as_bytes();
    let (mut start_dot, mut start_part, mut end) = (None::<usize>, 0usize, None::<usize>);
    let mut matched_slash = true;
    let mut pre_dot_state = 0i8;
    for i in (0..bytes.len()).rev() {
        let c = bytes[i];
        if c == b'/' {
            if !matched_slash {
                start_part = i + 1;
                break;
            }
            continue;
        }
        if end.is_none() {
            matched_slash = false;
            end = Some(i + 1);
        }
        if c == b'.' {
            if start_dot.is_none() {
                start_dot = Some(i);
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot.is_some() {
            pre_dot_state = -1;
        }
    }
    match (start_dot, end) {
        (Some(dot), Some(end)) if pre_dot_state != 0 && !(pre_dot_state == 1 && dot + 1 == end && dot == start_part + 1) => &path[dot..end],
        _ => "",
    }
}

/// A capture saved on the server (`Browser.FileInfo`).
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub bytes: usize,
    pub path: PathBuf,
}

/// `BrowserFiles.exportRoot`: a session owns one private cache tree. Neither file names nor session IDs are
/// interpreted as directory paths.
pub fn export_root(cache: &Path, session_id: &str) -> PathBuf {
    use sha2::Digest;
    cache.join("browser-exports").join(hex::encode(sha2::Sha256::digest(session_id.as_bytes())))
}

/// Where one result's files are saved (`BrowserFiles.exportPaths`): `<root>/<uuid>/<index>/<name>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub directory: PathBuf,
    pub paths: Vec<PathBuf>,
}

pub fn export_paths(files: &[File], root: &Path) -> Plan {
    let directory = root.join(uuid::Uuid::new_v4().to_string());
    let paths = files.iter().enumerate().map(|(index, file)| directory.join(index.to_string()).join(capture_name(&file.name))).collect();
    Plan { directory, paths }
}

/// `BrowserFiles.save`: writes captures to their planned paths, private to the server's user.
pub fn save(files: &[File], plan: &Plan) -> Result<Vec<Saved>, ToolError> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    if files.iter().map(|f| f.data.len()).sum::<usize>() > MAX_FILE_BYTES {
        return Err(failure(
            "save",
            NodeError::plain(
                "Capture files exceed the 5 MiB total transfer limit. Use a smaller screenshot, a shorter trace/profile, or a smaller page for heap capture; do not retry the identical capture.",
            ),
        ));
    }
    let mkdir = |path: &Path, recursive: bool| -> Result<(), NodeError> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(recursive);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(path).map_err(|e| NodeError::fs(&e, "mkdir", Some(path)))
    };
    let parent = oc_tools::util::dirname(&plan.directory);
    mkdir(&parent, true).map_err(|e| failure("save", e))?;
    mkdir(&plan.directory, false).map_err(|e| failure("save", e))?;
    let mut out = Vec::with_capacity(files.len());
    for (file, path) in files.iter().zip(&plan.paths) {
        mkdir(&oc_tools::util::dirname(path), false).map_err(|e| failure("save", e))?;
        write_new(path, &file.data).map_err(|e| failure("save", NodeError::fs(&e, "open", Some(path))))?;
        out.push(Saved { id: file.id.clone(), name: file.name.clone(), mime: file.mime.clone(), bytes: file.data.len(), path: path.clone() });
    }
    Ok(out)
}

fn write_new(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(data)
}

/// `captureName`: a file name that cannot leave its directory or name a Windows device.
pub fn capture_name(name: &str) -> String {
    let mut units: Vec<char> = Vec::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            units.push(c);
        } else {
            // One `_` per UTF-16 code unit, like the regex replacement.
            units.extend(std::iter::repeat_n('_', c.len_utf16()));
        }
    }
    let start = units.len().saturating_sub(160);
    let sanitized: String = units[start..].iter().collect();
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." || device(&sanitized) {
        return "capture".into();
    }
    sanitized
}

/// `/^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?$/i`
fn device(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or("");
    matches!(stem, "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// `failure(operation, error)`: the tool error for a server-side file operation.
fn failure(operation: &str, error: NodeError) -> ToolError {
    let detail = js_slice(&error.message, 400);
    let code = match &error.code {
        Some(code) if !detail.starts_with(code.as_str()) => format!("{code}: "),
        _ => String::new(),
    };
    let recovery = if operation == "save" {
        "The browser may have completed the capture, but no server-local export is confirmed. Check free space and write access on the server. Use browser.files.list({tabID}) and browser.files.get({tabID,fileID}) to retrieve an existing completed capture instead of repeating its browser action."
    } else {
        "Upload paths are on the server, not the desktop. Check that each path exists, is a file, and is readable on the server; correct paths or select smaller files before retrying."
    };
    ToolError::with_cause(
        format!("Cannot {operation} browser files on the server. {recovery} Details: {code}{detail}"),
        ErrorCause::Error(error.message),
    )
}

/// `text.slice(0, n)` in UTF-16 code units.
fn js_slice(text: &str, n: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > n {
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_names_never_escape_or_name_devices() {
        for (input, output) in [
            ("..", "capture"),
            (".", "capture"),
            ("CON.txt", "capture"),
            ("lpt1", "capture"),
            ("report.html", "report.html"),
            ("", "capture"),
            ("a/b\\c d.png", "a_b_c_d.png"),
            ("é.png", "_.png"),
            ("😀.png", "__.png"),
            ("com1.tar.gz", "capture"),
            ("nul", "capture"),
            ("conx", "conx"),
            ("com0", "com0"),
            ("../CON.txt", ".._CON.txt"),
        ] {
            assert_eq!(capture_name(input), output, "{input}");
        }
        let long = format!("{}.png", "x".repeat(200));
        assert_eq!(capture_name(&long).len(), 160);
        assert!(capture_name(&long).ends_with(".png"));
    }

    #[test]
    fn saved_captures_stay_in_their_directories() {
        let file = |name: &str| File {
            id: format!("file_{}", uuid::Uuid::new_v4()),
            name: name.into(),
            mime: "text/plain".into(),
            data: name.as_bytes().to_vec(),
        };
        let files = [file(".."), file("."), file("CON.txt"), file("lpt1"), file("report.html")];
        let root = std::env::temp_dir().join(format!("ocd-browser-exports-{}", uuid::Uuid::new_v4()));
        let saved = save(&files, &export_paths(&files, &root)).unwrap();
        let names: Vec<String> = saved.iter().map(|s| s.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["capture", "capture", "capture", "capture", "report.html"]);
        assert_eq!(saved.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["..", ".", "CON.txt", "lpt1", "report.html"]);
        assert_eq!(std::fs::read_to_string(&saved[0].path).unwrap(), "..");
        // `<root>/<uuid>/<index>/<name>`, private to the server's user.
        assert_eq!(saved[0].path.parent().unwrap().parent().unwrap().parent().unwrap(), root);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&saved[0].path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(saved[0].path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_owns_one_hashed_export_tree() {
        let root = export_root(Path::new("/cache"), "ses_1");
        assert_eq!(root, Path::new("/cache/browser-exports").join(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"ses_1"))));
        assert_ne!(export_root(Path::new("/cache"), "../ses_1"), root);
    }

    #[test]
    fn uploads_read_the_authorized_regular_file_and_keep_its_display_name() {
        let dir = std::env::temp_dir().join(format!("ocd-browser-files-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.PNG"), b"png").unwrap();
        let paths = vec![dir.join("a.PNG")];
        let files = read(&physical(&paths).unwrap(), &paths).unwrap();
        assert_eq!((files[0].name.as_str(), files[0].mime.as_str(), files[0].data.as_slice()), ("a.PNG", "image/png", &b"png"[..]));
        assert!(files[0].id.starts_with("file_") && files[0].id.len() == 41);
        let missing = physical(&[dir.join("missing.txt")]).unwrap_err();
        assert_eq!(
            missing.message,
            format!(
                "Cannot read browser files on the server. Upload paths are on the server, not the desktop. Check that each path exists, is a file, and is readable on the server; correct paths or select smaller files before retrying. Details: ENOENT: no such file or directory, realpath '{}'",
                dir.join("missing.txt").display()
            )
        );
        let directory = read(&[dir.join("sub")], &[dir.join("sub")]).unwrap_err();
        assert!(directory.message.ends_with("Details: Upload paths must name regular files."), "{}", directory.message);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn upload_paths_resolve_on_the_server() {
        let home = Path::new("/home/user");
        assert_eq!(upload_path(Path::new("/work"), "a.txt", home), Path::new("/work/a.txt"));
        assert_eq!(upload_path(Path::new("/work"), "../b.txt", home), Path::new("/b.txt"));
        assert_eq!(upload_path(Path::new("/work"), "~/c.txt", home), Path::new("/home/user/c.txt"));
        assert_eq!(upload_path(Path::new("/work"), "~", home), Path::new("/home/user"));
    }

    #[cfg(unix)]
    #[test]
    fn entries_are_decided_from_their_text() {
        let dir = Path::new("/work");
        assert_eq!(entry("https://example.com/report.html", dir), None);
        assert_eq!(entry("skill://browser/SKILL.md", dir), None);
        assert_eq!(entry("site/index.html#L2", dir), Some(Entry::Inside { absolute: dir.join("site/index.html"), entry: "site/index.html".into() }));
        assert_eq!(entry(" site/index.html:3:4 ", dir), Some(Entry::Inside { absolute: dir.join("site/index.html"), entry: "site/index.html".into() }));
        assert_eq!(entry("file:///work/a%20b.html", dir), Some(Entry::Inside { absolute: dir.join("a b.html"), entry: "a b.html".into() }));
        assert_eq!(entry("file://localhost/work/x.html", dir), Some(Entry::Inside { absolute: dir.join("x.html"), entry: "x.html".into() }));
        assert_eq!(entry("file://server/work/x.html", dir), Some(Entry::Outside { absolute: "file://server/work/x.html".into() }));
        assert_eq!(entry("file:///work/a%2Fb.html", dir), Some(Entry::Unresolved));
        assert_eq!(entry("../x.html", dir), Some(Entry::Outside { absolute: "/x.html".into() }));
        assert_eq!(entry("site/\u{1}.html", dir), Some(Entry::Invalid { absolute: dir.join("site/\u{1}.html") }));
        assert_eq!(entry(".", dir), Some(Entry::Inside { absolute: dir.into(), entry: String::new() }));
        assert!(address("https://x") && address("skill:x") && address("file:/x") && !address("C:/x") && !address("x.html"));
    }

    /// tools.test.ts "a workspace file's path resolves the way the file panel resolves it".
    #[cfg(unix)]
    #[tokio::test]
    async fn a_workspace_files_path_resolves_the_way_the_file_panel_resolves_it() {
        let directory = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("ocd-browser-preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(directory.join("site/docs")).unwrap();
        std::fs::write(directory.join("site/index.html"), "<h1>hi</h1>").unwrap();
        let free = |_: PathBuf| async { Ok::<(), ToolError>(()) };
        let locate_in = |path: String, dir: PathBuf| async move { locate(&path, &dir, free).await.unwrap() };
        let page = directory.join("site/index.html");
        std::os::unix::fs::symlink(&directory, directory.join("site/docs/other")).unwrap();
        let narrower = directory.join("site/docs");
        for path in [page.display().to_string(), "../index.html".into(), "other/site/index.html".into()] {
            assert!(locate_in(path.clone(), narrower.clone()).await.unwrap().outside, "{path}");
        }
        let found = Located { absolute: page.clone(), found: true, directory: false, outside: false, invalid: false };
        // A backslash is a separator on every server, as it is in the pane.
        for path in ["site/index.html", "./site/index.html", "site\\index.html", "site/index.html:3", "site/index.html#L2"] {
            assert_eq!(locate_in(path.into(), directory.clone()).await, Some(found.clone()), "{path}");
        }
        assert_eq!(locate_in(page.display().to_string(), directory.clone()).await, Some(found.clone()));
        let url = url::Url::from_file_path(&page).unwrap().to_string();
        assert_eq!(locate_in(url, directory.clone()).await, Some(found.clone()));
        // No implicit directory walk for an agent: it has permission only for the exact entry it named.
        assert!(!locate_in("index.html".into(), directory.clone()).await.unwrap().found);
        let missing = Located { absolute: directory.join("missing.html"), found: false, directory: false, outside: false, invalid: false };
        assert_eq!(locate_in("missing.html".into(), directory.clone()).await, Some(missing));
        assert!(!locate_in(directory.join("nowhere/x.png").display().to_string(), directory.clone()).await.unwrap().found);
        let folder = Located { absolute: directory.join("site/docs"), found: false, directory: true, outside: false, invalid: false };
        for path in ["site/docs", "site\\docs"] {
            assert_eq!(locate_in(path.into(), directory.clone()).await, Some(folder.clone()), "{path}");
        }
        for path in ["https://example.com/report.html", "skill://browser/SKILL.md"] {
            assert_eq!(locate_in(path.into(), directory.clone()).await, None);
        }
        // A workspace reached through a link (macOS's tmpdir is under /private) keeps its own spelling and asks once.
        let linked = PathBuf::from(format!("{}-link", directory.display()));
        std::os::unix::fs::symlink(&directory, &linked).unwrap();
        let approved = std::sync::Mutex::new(Vec::new());
        let through = locate("site/index.html", &linked, |absolute| {
            approved.lock().unwrap().push(absolute);
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert_eq!(through, Some(Located { absolute: linked.join("site/index.html"), found: true, directory: false, outside: false, invalid: false }));
        assert_eq!(*approved.lock().unwrap(), vec![linked.join("site/index.html")]);
        std::fs::remove_file(&linked).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn node_path_helpers() {
        assert_eq!(basename("dir/file.txt"), "file.txt");
        assert_eq!(basename("dir/"), "dir");
        assert_eq!(extname("a/b.tar.GZ"), ".GZ");
        assert_eq!(extname(".bashrc"), "");
        assert_eq!(extname("file."), ".");
        for (input, ext) in
            [("..x", ".x"), ("a/..x", ".x"), ("...", "."), ("..", ""), ("x..", "."), ("/", ""), ("", ""), (".a.b", ".b"), ("dir/", "")]
        {
            assert_eq!(extname(input), ext, "{input}");
        }
    }
}
