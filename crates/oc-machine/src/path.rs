//! Environment paths (2.4.5 `environment/path.ts`): `gpu:/work/a`, `gpu:~/a`, `win:C:\a`, `local:/a`, `wrk_…:/x`,
//! and the path rules of the machine they name (Node's `path.posix` and `path.win32`, the parts machines use).

/// The server's own machine.
pub const LOCAL: &str = "local";

/// `Workspace.ID`: `^wrk_[A-Za-z0-9_-]+$`.
pub fn is_workspace_id(name: &str) -> bool {
    name.strip_prefix("wrk_").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

fn is_reserved(name: &str) -> bool {
    name == LOCAL || is_workspace_id(name)
}

fn is_environment_prefix(name: &str) -> bool {
    is_reserved(name) || crate::wire::is_name(name)
}

/// An environment path split into its environment and the rest as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub environment: String,
    pub path: String,
}

fn split_colon(text: &str) -> Option<(&str, &str)> {
    let colon = text.find(':')?;
    if colon <= 1 {
        return None;
    }
    Some((&text[..colon], &text[colon + 1..]))
}

fn drive_rooted(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn rooted(named: &Parsed) -> bool {
    named.path.starts_with('/')
        || named.path.starts_with('~')
        || (crate::wire::is_name(&named.environment) && (drive_rooted(&named.path) || named.path.starts_with('\\')))
        || (named.environment == LOCAL && cfg!(windows) && (drive_rooted(&named.path) || named.path.starts_with("\\\\")))
}

/// `EnvironmentPath.parse`: a bare Windows drive (`C:\a`) or a URL is not an environment path.
pub fn parse(text: &str) -> Option<Parsed> {
    let (prefix, path) = split_colon(text)?;
    if path.starts_with("//") || !is_environment_prefix(prefix) {
        return None;
    }
    let named = Parsed { environment: prefix.into(), path: path.into() };
    rooted(&named).then_some(named)
}

/// What `typed` refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Typed {
    /// `Machine.NotAbsolute`.
    #[error("Machine paths are absolute or start with ~/: write {} or {machine}:~/… (for a local folder with that name, start with ./)", if *.windows { format!("{machine}:C:\\…") } else { format!("{machine}:/…") })]
    NotAbsolute { machine: String, windows: bool },
    /// `Machines.NotFound`.
    #[error("No machine named {}.", serde_json::to_string(.0).unwrap_or_default())]
    NotFound(String),
}

/// `EnvironmentPath.typed`: text someone typed, an environment path or `None` for a plain path here. A known
/// environment's non-rooted text, and a rooted path under a machine-like prefix that is no machine name, are refused.
pub fn typed(text: &str, has: impl Fn(&str) -> bool) -> Result<Option<Parsed>, Typed> {
    let Some((prefix, path)) = split_colon(text) else { return Ok(None) };
    if path.starts_with("//") {
        return Ok(None);
    }
    if is_environment_prefix(prefix) {
        let named = Parsed { environment: prefix.into(), path: path.into() };
        if rooted(&named) {
            return Ok(Some(named));
        }
        if has(prefix) {
            return Err(Typed::NotAbsolute { machine: prefix.into(), windows: false });
        }
        return Ok(None);
    }
    let machine_like = prefix.len() >= 2
        && prefix.len() <= 63
        && prefix.as_bytes()[0].is_ascii_alphabetic()
        && prefix.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let rooted_rest = (path.starts_with('/') && !path.starts_with("//")) || path.starts_with('~') || drive_rooted(path) || path.starts_with('\\');
    if machine_like && rooted_rest {
        return Err(Typed::NotFound(prefix.into()));
    }
    Ok(None)
}

/// An environment path's text.
pub fn format(environment: &str, path: &str) -> String {
    format!("{environment}:{path}")
}

/// A local path kept from reading as an environment path via a leading `./`.
pub fn local(path: &str, reserved_only: bool) -> String {
    match parse(path) {
        Some(parsed) if !reserved_only || is_reserved(&parsed.environment) => format!("./{path}"),
        _ => path.to_string(),
    }
}

/// A machine's path rules: POSIX, or Windows (`win32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    pub windows: bool,
}

impl Rules {
    pub fn sep(self) -> char {
        if self.windows { '\\' } else { '/' }
    }

    fn is_sep(self, c: char) -> bool {
        c == '/' || (self.windows && c == '\\')
    }

    /// The root of a path (`path.parse(p).root`): `/`; or on Windows `C:\`, `C:`, `\`, or `\\server\share\`.
    pub fn root(self, path: &str) -> String {
        if !self.windows {
            return if path.starts_with('/') { "/".into() } else { String::new() };
        }
        let chars: Vec<char> = path.chars().collect();
        if chars.len() >= 2 && self.is_sep(chars[0]) && self.is_sep(chars[1]) {
            // UNC: \\server\share\
            let rest: String = chars[2..].iter().collect();
            let mut parts = rest.splitn(3, ['\\', '/']);
            let server = parts.next().unwrap_or("");
            let share = parts.next();
            if let (false, Some(share)) = (server.is_empty(), share)
                && !share.is_empty()
            {
                let tail = if parts.next().is_some() { "\\" } else { "" };
                return format!("\\\\{server}\\{share}{tail}");
            }
            return "\\".into();
        }
        if chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
            if chars.len() >= 3 && self.is_sep(chars[2]) {
                return format!("{}:\\", chars[0]);
            }
            return format!("{}:", chars[0]);
        }
        if chars.first().is_some_and(|c| self.is_sep(*c)) {
            return "\\".into();
        }
        String::new()
    }

    pub fn is_absolute(self, path: &str) -> bool {
        if !self.windows {
            return path.starts_with('/');
        }
        let root = self.root(path);
        root.ends_with('\\') || root.starts_with("\\\\")
    }

    /// `path.normalize`.
    pub fn normalize(self, path: &str) -> String {
        if path.is_empty() {
            return ".".into();
        }
        let root = self.root(path);
        let rest = &path[root.len().min(path.len())..];
        let rest = if self.windows && root.len() > path.len() { "" } else { rest };
        let absolute = root.ends_with(['/', '\\']) || (self.windows && root.starts_with("\\\\"));
        let trailing = path.ends_with(|c| self.is_sep(c)) && !rest.is_empty();
        let mut out: Vec<&str> = Vec::new();
        for segment in rest.split(|c| self.is_sep(c)) {
            match segment {
                "" | "." => {}
                ".." => {
                    if out.last().is_some_and(|s| *s != "..") {
                        out.pop();
                    } else if !absolute {
                        out.push("..");
                    }
                }
                s => out.push(s),
            }
        }
        let sep = self.sep().to_string();
        let root = if self.windows { root.replace('/', "\\") } else { root };
        let mut result = format!("{root}{}", out.join(&sep));
        if result.is_empty() {
            return ".".into();
        }
        if trailing && !result.ends_with(self.sep()) {
            result.push(self.sep());
        }
        result
    }

    /// `path.join`.
    pub fn join(self, base: &str, rest: &str) -> String {
        if rest.is_empty() {
            return self.normalize(base);
        }
        self.normalize(&format!("{base}{}{rest}", self.sep()))
    }

    /// `path.basename`.
    pub fn basename(self, path: &str) -> String {
        let trimmed = path.trim_end_matches(|c| self.is_sep(c));
        let base = trimmed.rsplit(|c| self.is_sep(c)).next().unwrap_or("");
        if self.windows && base.len() == 2 && base.ends_with(':') { String::new() } else { base.to_string() }
    }

    /// `path.dirname`.
    pub fn dirname(self, path: &str) -> String {
        let root = self.root(path);
        let trimmed = path.trim_end_matches(|c| self.is_sep(c));
        match trimmed.rfind(|c| self.is_sep(c)) {
            Some(i) if i + 1 > root.len() => trimmed[..i].to_string(),
            Some(_) => root,
            None if !root.is_empty() => root,
            None => ".".into(),
        }
    }
}

impl Rules {
    fn trim_trailing(self, path: String) -> String {
        let root = self.root(&path).len();
        let mut path = path;
        while path.len() > root.max(1) && path.ends_with(|c| self.is_sep(c)) {
            path.pop();
        }
        path
    }

    /// `path.resolve(origin, path)` for an absolute `origin`: an absolute `path` stands alone, a Windows path rooted
    /// on the current drive (`\x`) takes `origin`'s drive, anything else is joined to `origin`. No trailing separator.
    pub fn resolve(self, origin: &str, path: &str) -> String {
        let joined = if self.is_absolute(path) {
            path.to_string()
        } else if self.windows && self.root(path) == "\\" {
            format!("{}{path}", self.root(origin).trim_end_matches(['\\', '/']))
        } else if path.is_empty() {
            origin.to_string()
        } else {
            format!("{origin}{}{path}", self.sep())
        };
        self.trim_trailing(self.normalize(&joined))
    }

    /// `FSUtil.contains(parent, child, rules)`: `child` is `parent` or under it, ignoring case on Windows.
    pub fn contains(self, parent: &str, child: &str) -> bool {
        let fold = |value: &str| {
            let value = self.trim_trailing(self.normalize(value));
            if self.windows { value.to_lowercase() } else { value }
        };
        let (parent, child) = (fold(parent), fold(child));
        if child == parent {
            return true;
        }
        let prefix = if parent.ends_with(|c| self.is_sep(c)) { parent } else { format!("{parent}{}", self.sep()) };
        child.starts_with(&prefix)
    }

    /// The length of a path's root (`path.parse(p).root.length`).
    pub fn root_len(self, path: &str) -> usize {
        self.root(path).len()
    }
}

/// `EnvironmentPath.resource`: Windows drive paths use forward slashes; UNC shares keep backslashes.
pub fn resource(environment: &str, value: &str, rules: Rules) -> String {
    if !rules.windows {
        return format(environment, value);
    }
    let native = rules.normalize(value);
    let shown = if drive_rooted(&native) { native.replace('\\', "/") } else { native };
    format(environment, &shown)
}
