//! Native macOS `.app` launchers (`cowsh app`).
//!
//! `cowsh app sync` inspects FreeDesktop `.desktop` entries inside a frozen Linux snapshot
//! and generates Spotlight-indexable macOS `.app` bundles under `~/Applications/cowsh Apps/`.
//! GUI apps launch with `cowsh --gui`, which uses cowsh's built-in Wayland-to-macOS window host.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::shim::rewrite_host_arg;
use crate::store::{Store, validate_name};
use crate::{HostMount, shell_single_quote};

/// Default guest mount point for `$HOME` when launching a desktop app.
pub const DEFAULT_APP_GUEST_HOME: &str = "/host-home";
/// Guest mount point for per-app persistent state when `$HOME` is not mounted or
/// `$COWSH_HOME` lives outside `$HOME`.
pub const DEFAULT_APP_STATE_GUEST_HOME: &str = "/app-home";
/// Marker line embedded in generated `.app/Contents/MacOS/launcher` scripts for safe removal.
pub const APP_LAUNCHER_MARKER: &str = "# cowsh-app v1";
const APP_LAUNCHER_HEADER: &str = "#!/bin/sh\n# cowsh-app v1\n";
const APP_REGISTRY_LOCK: &str = ".apps.lock";
const APP_HEADER_READ_LIMIT: u64 = 256;
const APP_LOG_TAIL_BYTES: u64 = 256 * 1024;
const MAX_ICON_BYTES: usize = 2 * 1024 * 1024;
const MAX_ICON_DIM: u32 = 4096;
const MAX_BUNDLE_NAME_BYTES: usize = 200;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
/// Sentinel emitted between `.desktop` files during guest scan.
const DESKTOP_SCAN_BEGIN: &str = "___COWSH_DESKTOP_BEGIN___";
const DESKTOP_SCAN_END: &str = "___COWSH_DESKTOP_END___";
const ICON_B64_BEGIN: &str = "___COWSH_ICON_B64_BEGIN___";
const ICON_B64_END: &str = "___COWSH_ICON_B64_END___";

/// Display server backend preference when launching a Linux GUI app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AppBackend {
    /// Prefer Wayland with automatic fallback to Xwayland/X11.
    #[default]
    Auto,
    /// Force native Wayland.
    Wayland,
    /// Force X11 via Xwayland (`DISPLAY=:0`, unsetting `WAYLAND_DISPLAY`).
    X11,
}

/// Optional runtime overrides for `cowsh app launch`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppLaunchOptions {
    pub backend: AppBackend,
    pub no_sandbox: bool,
    pub software_gl: bool,
    pub verbose: bool,
}

/// Parsed FreeDesktop `.desktop` application entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopEntry {
    pub desktop_id: String,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub comment: Option<String>,
    pub exec: String,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub categories: Vec<String>,
}

/// Persisted macOS `.app` launcher specification stored in `$COWSH_HOME/apps/apps.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSpec {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub comment: Option<String>,
    pub snapshot: String,
    pub exec: String,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default = "default_true")]
    pub gui: bool,
    #[serde(default = "default_true")]
    pub net: bool,
    #[serde(default = "default_true")]
    pub mount_home: bool,
    #[serde(default = "default_guest_home")]
    pub guest_home: String,
    #[serde(default)]
    pub persist: bool,
    pub bundle_path: PathBuf,
    #[serde(default)]
    pub desktop_id: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
}

/// Computed guest launch plan (command + optional VirtIO-fs mount) for a registered app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLaunchPlan {
    pub command: String,
    pub mount: Option<HostMount>,
}

fn default_true() -> bool {
    true
}

fn default_guest_home() -> String {
    DEFAULT_APP_GUEST_HOME.to_owned()
}

fn dir_is_writable(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let Ok(cstr) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    unsafe { libc::access(cstr.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

/// Default macOS Applications directory for Spotlight-indexed cowsh launchers.
///
/// Respects `COWSH_APPS_DIR` first, then prefers `/Applications` when writable so
/// installed Linux apps appear directly alongside native macOS apps, and falls back
/// to `~/Applications/cowsh Apps`.
pub fn default_apps_bundle_dir() -> io::Result<PathBuf> {
    if let Ok(override_dir) = std::env::var("COWSH_APPS_DIR")
        && !override_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(override_dir));
    }
    let system_apps = PathBuf::from("/Applications");
    if dir_is_writable(&system_apps) {
        return Ok(system_apps);
    }
    fallback_user_apps_dir()
}

fn fallback_user_apps_dir() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "HOME is not set; pass --dir or set COWSH_APPS_DIR",
        )
    })?;
    Ok(PathBuf::from(home).join("Applications").join("cowsh Apps"))
}

/// Host directory storing per-app persistent state (`$COWSH_HOME/apps/<slug>/home`).
pub fn app_state_home(store: &Store, slug: &str) -> io::Result<PathBuf> {
    validate_app_slug(slug)?;
    Ok(store.apps_dir().join(slug).join("home"))
}

/// Host path to a registered app's launch log (`$COWSH_HOME/apps/<slug>/launch.log`).
pub fn app_log_path(store: &Store, slug: &str) -> io::Result<PathBuf> {
    validate_app_slug(slug)?;
    Ok(store.apps_dir().join(slug).join("launch.log"))
}

struct AppsLock {
    file: File,
}

impl AppsLock {
    fn acquire(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock_path = dir.join(APP_REGISTRY_LOCK);
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&lock_path)?;
        #[cfg(unix)]
        {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { file })
    }
}

impl Drop for AppsLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_file_atomic_exclusive(
    dir: &Path,
    prefix: &str,
    bytes: &[u8],
    dest: &Path,
    mode: u32,
) -> io::Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut attempt = 0u32;
    let (mut file, tmp_path) = loop {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(
            ".{prefix}.{}.{nanos}.{seq}.tmp",
            std::process::id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        match opts.open(&candidate) {
            Ok(f) => break (f, candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 64 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp_path, dest)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn ensure_not_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to follow symlink at {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn ensure_real_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected real directory at {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(path),
        Err(e) => Err(e),
    }
}

/// Reads up to the last `max_lines` lines from an app's `launch.log` (bounded to the last 256 KiB).
/// Returns `Ok(None)` if no log file exists yet.
pub fn read_app_log(store: &Store, slug: &str, max_lines: usize) -> io::Result<Option<String>> {
    let path = app_log_path(store, slug)?;
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) if !m.file_type().is_symlink() && m.is_file() => m,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut file = File::open(&path)?;
    let file_len = meta.len();
    let truncated = file_len > APP_LOG_TAIL_BYTES;
    if truncated {
        file.seek(SeekFrom::End(-(APP_LOG_TAIL_BYTES as i64)))?;
    }
    let mut buf = Vec::with_capacity(file_len.min(APP_LOG_TAIL_BYTES) as usize);
    file.take(APP_LOG_TAIL_BYTES).read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated && let Some(pos) = text.find('\n') {
        text.drain(..=pos);
    }
    if max_lines == 0 {
        return Ok(Some(text));
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    Ok(Some(lines[start..].join("\n")))
}

/// Removes an app's `launch.log` if present. Returns `true` if a file was removed.
pub fn clear_app_log(store: &Store, slug: &str) -> io::Result<bool> {
    let path = app_log_path(store, slug)?;
    if !path.is_file() {
        return Ok(false);
    }
    fs::remove_file(&path)?;
    Ok(true)
}

/// Clears a registered app's persistent `home/` directory (`$COWSH_HOME/apps/<slug>/home`),
/// preserving `launch.log`. Returns `true` if saved state existed and was removed.
pub fn reset_app_state(store: &Store, slug: &str) -> io::Result<bool> {
    let home_dir = app_state_home(store, slug)?;
    match fs::symlink_metadata(&home_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::remove_file(&home_dir)?;
            Ok(true)
        }
        Ok(_) => {
            fs::remove_dir_all(&home_dir)?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Validates and normalizes an app slug (`a-z`, `0-9`, `-`, `_`).
pub fn sanitize_app_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if matches!(c, '-' | '_' | '.' | ' ') && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "linux-app".to_owned()
    } else if out.len() > 64 {
        out.truncate(64);
        out.trim_end_matches('-').to_owned()
    } else {
        out
    }
}

/// Validates an explicit user-provided app slug.
pub fn validate_app_slug(slug: &str) -> io::Result<()> {
    if slug.is_empty()
        || slug.len() > 64
        || slug == "."
        || slug == ".."
        || !slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "invalid app slug `{slug}`; use 1..64 ASCII letters, digits, dashes, or underscores"
            ),
        ));
    }
    Ok(())
}

/// Sanitizes an application display name for use as a macOS `.app` bundle directory name.
pub fn sanitize_bundle_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | ':' | '\0' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    let mut capped = if trimmed.is_empty() {
        "Linux App".to_owned()
    } else {
        trimmed.to_owned()
    };
    if capped.len() > MAX_BUNDLE_NAME_BYTES {
        let mut end = MAX_BUNDLE_NAME_BYTES;
        while !capped.is_char_boundary(end) {
            end -= 1;
        }
        capped.truncate(end);
        capped = capped.trim().trim_end_matches('.').to_owned();
        if capped.is_empty() {
            return "Linux App".to_owned();
        }
    }
    capped
}

/// Strips FreeDesktop `Exec=` field codes (`%f`, `%F`, `%u`, `%U`, `%i`, `%c`, `%k`, etc.)
/// and unescapes `%%` -> `%`, preserving whitespace inside quoted arguments.
pub fn clean_desktop_exec(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if ch == '\0' || ch == '\r' || ch == '\n' {
            continue;
        }
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            out.push(ch);
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            out.push(ch);
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push(ch);
            continue;
        }
        if ch == '%' {
            match chars.peek().copied() {
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                Some(
                    'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm',
                ) => {
                    chars.next();
                }
                _ => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }
    // Collapse redundant whitespace only outside quotes.
    let mut collapsed = String::with_capacity(out.len());
    let mut in_space = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in out.trim().chars() {
        if escaped {
            collapsed.push(ch);
            escaped = false;
            in_space = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            collapsed.push(ch);
            escaped = true;
            in_space = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            collapsed.push(ch);
            in_space = false;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            collapsed.push(ch);
            in_space = false;
            continue;
        }
        if ch.is_ascii_whitespace() {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    collapsed
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((key, _val)) = tok.split_once('=') else {
        return false;
    };
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Tokenizes a FreeDesktop `Exec=` line into `(env_assignments, argv)`, handling quotes and
/// escapes and rejecting unquoted shell metacharacters.
fn tokenize_desktop_exec(exec: &str) -> io::Result<(Vec<String>, Vec<String>)> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_tok = false;
    let mut quote: Option<char> = None;
    let mut chars = exec.chars();

    while let Some(ch) = chars.next() {
        if ch.is_control() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Exec line contains control characters",
            ));
        }
        if let Some(q) = quote {
            if q == '"' && ch == '\\' {
                let Some(next) = chars.next() else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Exec line has trailing backslash inside double quotes",
                    ));
                };
                if next.is_control() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Exec line contains control characters",
                    ));
                }
                match next {
                    '"' | '`' | '$' | '\\' => cur.push(next),
                    other => {
                        cur.push('\\');
                        cur.push(other);
                    }
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                in_tok = true;
            }
            '\\' => {
                let Some(next) = chars.next() else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Exec line has trailing backslash",
                    ));
                };
                if next.is_control() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Exec line contains control characters",
                    ));
                }
                cur.push(next);
                in_tok = true;
            }
            ';' | '|' | '&' | '`' | '$' | '(' | ')' | '<' | '>' => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Exec line contains unquoted shell metacharacter `{ch}`"),
                ));
            }
            c if c.is_ascii_whitespace() => {
                if in_tok {
                    tokens.push(std::mem::take(&mut cur));
                    in_tok = false;
                }
            }
            other => {
                cur.push(other);
                in_tok = true;
            }
        }
    }
    if quote.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Exec line has unterminated quote",
        ));
    }
    if in_tok {
        tokens.push(cur);
    }

    let mut envs = Vec::new();
    let mut idx = 0usize;
    if tokens.first().map(String::as_str) == Some("env") {
        idx = 1;
    }
    while idx < tokens.len() && is_env_assignment(&tokens[idx]) {
        envs.push(tokens[idx].clone());
        idx += 1;
    }
    let argv: Vec<String> = tokens.into_iter().skip(idx).collect();
    if argv.is_empty() || argv[0].is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Exec line has no executable command",
        ));
    }
    Ok((envs, argv))
}

/// Parses a single FreeDesktop `.desktop` file into a `DesktopEntry`.
/// Returns `None` for non-`Application` entries, `NoDisplay=true`, `Hidden=true`, or missing `Name`/`Exec`.
pub fn parse_desktop_entry(filename: &str, content: &str) -> Option<DesktopEntry> {
    let mut in_section = false;
    let mut entry_type: Option<String> = None;
    let mut name: Option<String> = None;
    let mut comment: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut workdir: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut terminal = false;
    let mut no_display = false;
    let mut hidden = false;
    let mut categories = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line == "[Desktop Entry]";
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = Some(val.to_owned()),
            "Name" if name.is_none() => name = Some(val.to_owned()),
            "Comment" if comment.is_none() => comment = Some(val.to_owned()),
            "Exec" => exec = Some(val.to_owned()),
            "Path" if !val.is_empty() => workdir = Some(val.to_owned()),
            "Icon" => icon = Some(val.to_owned()),
            "Terminal" => terminal = val.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "Categories" => {
                categories = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
            }
            _ => {}
        }
    }

    if no_display || hidden {
        return None;
    }
    if entry_type.as_deref() != Some("Application") {
        return None;
    }
    let name = name?;
    let cleaned_exec = clean_desktop_exec(&exec?);
    if cleaned_exec.is_empty() {
        return None;
    }
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&name);
    let slug = sanitize_app_slug(stem);
    Some(DesktopEntry {
        desktop_id: filename.to_owned(),
        slug,
        name,
        comment,
        exec: cleaned_exec,
        workdir,
        icon,
        terminal,
        categories,
    })
}

/// POSIX shell command run inside a snapshot to dump all `.desktop` files in XDG precedence order.
pub fn build_desktop_scan_command() -> &'static str {
    "for d in /root/.local/share/applications /root/.local/share/flatpak/exports/share/applications /var/lib/flatpak/exports/share/applications /usr/local/share/applications /usr/share/applications; do \
       [ -d \"$d\" ] || continue; \
       for f in \"$d\"/*.desktop; do \
         [ -f \"$f\" ] || continue; \
         printf '___COWSH_DESKTOP_BEGIN___%s\\n' \"$(basename \"$f\")\"; \
         cat \"$f\"; \
         printf '\\n___COWSH_DESKTOP_END___\\n'; \
       done; \
     done"
}

/// Parses the output of `build_desktop_scan_command()` into deduplicated `DesktopEntry` items.
/// Earlier directories in the scan (for example `/root/.local/share/applications`) take precedence.
pub fn parse_desktop_scan_output(stdout: &str) -> Vec<DesktopEntry> {
    let mut by_slug: BTreeMap<String, DesktopEntry> = BTreeMap::new();
    let mut current_name: Option<String> = None;
    let mut buf = String::new();

    for line in stdout.lines() {
        if current_name.is_none()
            && let Some(name) = line.strip_prefix(DESKTOP_SCAN_BEGIN)
        {
            let trimmed = name.trim();
            if !trimmed.is_empty()
                && !trimmed.contains('/')
                && !trimmed.contains("..")
                && !trimmed.chars().any(|c| c.is_control())
            {
                current_name = Some(trimmed.to_owned());
                buf.clear();
            }
        } else if current_name.is_some() && line.trim() == DESKTOP_SCAN_END {
            if let Some(fname) = current_name.take()
                && let Some(entry) = parse_desktop_entry(&fname, &buf)
            {
                by_slug.entry(entry.slug.clone()).or_insert(entry);
            }
            buf.clear();
        } else if current_name.is_some() {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    by_slug.into_values().collect()
}

fn is_safe_icon_spec(icon: &str) -> bool {
    !icon.is_empty()
        && !icon.starts_with('-')
        && !icon
            .chars()
            .any(|c| c.is_control() || matches!(c, '*' | '?' | '[' | ']'))
        && !icon.split('/').any(|seg| seg == "..")
}

/// Builds a guest shell command that locates the highest-resolution PNG or SVG icon
/// for `icon` (either an absolute path or a FreeDesktop icon theme name), rasterizes
/// SVG/XPM icons to 512x512 PNG when a guest converter is available, and prints the
/// PNG payload as base64 between `ICON_B64_BEGIN` and `ICON_B64_END` (capped at 2 MiB).
pub fn build_icon_extract_command(icon: &str) -> String {
    let trimmed = icon.trim();
    if !is_safe_icon_spec(trimmed) {
        return ":".to_owned();
    }
    let icon_q = shell_single_quote(trimmed);
    let icon_esc = trimmed.replace('\\', "\\\\");
    let stem_esc = match trimmed.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s.replace('\\', "\\\\"),
        _ => icon_esc.clone(),
    };
    let icon_esc_q = shell_single_quote(&icon_esc);
    let stem_esc_q = shell_single_quote(&stem_esc);
    format!(
        "ICON={icon_q}; STEM=\"${{ICON%.*}}\"; ICON_PAT={icon_esc_q}; STEM_PAT={stem_esc_q}; FOUND=''; KIND=''; \
         if [ -f \"$ICON\" ]; then \
           case \"$ICON\" in \
             *.png|*.PNG) FOUND=\"$ICON\"; KIND=png ;; \
             *.svg|*.SVG) FOUND=\"$ICON\"; KIND=svg ;; \
             *.xpm|*.XPM) FOUND=\"$ICON\"; KIND=xpm ;; \
           esac; \
         fi; \
         if [ -z \"$FOUND\" ]; then \
           for root in \
             /root/.local/share/icons/hicolor \
             /root/.local/share/flatpak/exports/share/icons/hicolor \
             /var/lib/flatpak/exports/share/icons/hicolor \
             /usr/local/share/icons/hicolor \
             /usr/share/icons/hicolor; do \
             for sz in 512x512 256x256 192x192 128x128 96x96 64x64 48x48 32x32; do \
               for cand in \"$root/$sz/apps/$ICON.png\" \"$root/$sz/apps/$STEM.png\" \"$root/$sz/apps/$ICON\"; do \
                 if [ -f \"$cand\" ]; then \
                   case \"$cand\" in *.png|*.PNG) FOUND=\"$cand\"; KIND=png; break 3 ;; esac; \
                 fi; \
               done; \
             done; \
           done; \
         fi; \
         if [ -z \"$FOUND\" ]; then \
           for dir in /usr/local/share/pixmaps /usr/share/pixmaps /usr/share/icons; do \
             for cand in \"$dir/$ICON.png\" \"$dir/$STEM.png\" \"$dir/$ICON\"; do \
               if [ -f \"$cand\" ]; then \
                 case \"$cand\" in *.png|*.PNG) FOUND=\"$cand\"; KIND=png; break 2 ;; esac; \
               fi; \
             done; \
           done; \
         fi; \
         if [ -z \"$FOUND\" ]; then \
           for root in \
             /root/.local/share/icons/hicolor \
             /root/.local/share/flatpak/exports/share/icons/hicolor \
             /var/lib/flatpak/exports/share/icons/hicolor \
             /usr/local/share/icons/hicolor \
             /usr/share/icons/hicolor; do \
             for cand in \"$root/scalable/apps/$ICON.svg\" \"$root/scalable/apps/$STEM.svg\" \"$root/scalable/apps/$ICON\"; do \
               if [ -f \"$cand\" ]; then \
                 case \"$cand\" in *.svg|*.SVG) FOUND=\"$cand\"; KIND=svg; break 2 ;; esac; \
               fi; \
             done; \
           done; \
         fi; \
         if [ -z \"$FOUND\" ]; then \
           for dir in /usr/local/share/pixmaps /usr/share/pixmaps; do \
             for cand in \"$dir/$ICON.svg\" \"$dir/$STEM.svg\" \"$dir/$ICON.xpm\" \"$dir/$STEM.xpm\"; do \
               if [ -f \"$cand\" ]; then \
                 case \"$cand\" in \
                   *.svg|*.SVG) FOUND=\"$cand\"; KIND=svg; break 2 ;; \
                   *.xpm|*.XPM) FOUND=\"$cand\"; KIND=xpm; break 2 ;; \
                 esac; \
               fi; \
             done; \
           done; \
         fi; \
         if [ -z \"$FOUND\" ] && command -v find >/dev/null 2>&1; then \
           FOUND=$(find /usr/share/icons /usr/local/share/icons /usr/share/pixmaps /var/lib/flatpak/exports/share/icons /root/.local/share/icons \\( -type f -o -type l \\) \\( -iname \"$STEM_PAT.png\" -o -iname \"$ICON_PAT.png\" \\) 2>/dev/null | head -n 1); \
           if [ -n \"$FOUND\" ]; then KIND=png; else \
             FOUND=$(find /usr/share/icons /usr/local/share/icons /usr/share/pixmaps /var/lib/flatpak/exports/share/icons /root/.local/share/icons \\( -type f -o -type l \\) \\( -iname \"$STEM_PAT.svg\" -o -iname \"$ICON_PAT.svg\" \\) 2>/dev/null | head -n 1); \
             if [ -n \"$FOUND\" ]; then KIND=svg; fi; \
           fi; \
         fi; \
         OUT_PNG=''; TMP_DIR=''; \
         if [ \"$KIND\" = png ] && [ -f \"$FOUND\" ]; then \
           OUT_PNG=\"$FOUND\"; \
         elif [ \"$KIND\" = svg ] && [ -f \"$FOUND\" ]; then \
           TMP_DIR=$(mktemp -d /tmp/.cowsh-icon.XXXXXX 2>/dev/null || true); \
           if [ -n \"$TMP_DIR\" ]; then \
             TMP_PNG=\"$TMP_DIR/icon.png\"; \
             if command -v rsvg-convert >/dev/null 2>&1; then \
               rsvg-convert -w 512 -h 512 -o \"$TMP_PNG\" -- \"$FOUND\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
             elif command -v magick >/dev/null 2>&1; then \
               magick -limit memory 128MiB -limit map 256MiB -limit time 10 -background none -size 512x512 -- \"$FOUND\" \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
             elif command -v convert >/dev/null 2>&1; then \
               convert -limit memory 128MiB -limit map 256MiB -limit time 10 -background none -size 512x512 -- \"$FOUND\" \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
             elif command -v python3 >/dev/null 2>&1; then \
               python3 -c 'import sys; import gi; gi.require_version(\"GdkPixbuf\",\"2.0\"); from gi.repository import GdkPixbuf; pb=GdkPixbuf.Pixbuf.new_from_file_at_scale(sys.argv[1],512,512,True); pb.savev(sys.argv[2],\"png\",[],[])' \"$FOUND\" \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
             fi; \
           fi; \
         elif [ \"$KIND\" = xpm ] && [ -f \"$FOUND\" ]; then \
           TMP_DIR=$(mktemp -d /tmp/.cowsh-icon.XXXXXX 2>/dev/null || true); \
           if [ -n \"$TMP_DIR\" ]; then \
             TMP_PNG=\"$TMP_DIR/icon.png\"; \
             if command -v magick >/dev/null 2>&1; then \
               magick -limit memory 128MiB -limit map 256MiB -limit time 10 -- \"$FOUND\" \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
             elif command -v convert >/dev/null 2>&1; then \
               convert -limit memory 128MiB -limit map 256MiB -limit time 10 -- \"$FOUND\" \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
             fi; \
           fi; \
         fi; \
         if [ -n \"$OUT_PNG\" ] && [ -f \"$OUT_PNG\" ]; then \
           SZ=$(wc -c < \"$OUT_PNG\" 2>/dev/null || echo 9999999); \
           if [ \"$SZ\" -le {MAX_ICON_BYTES} ] && command -v base64 >/dev/null 2>&1; then \
             printf '{ICON_B64_BEGIN}\\n'; \
             base64 \"$OUT_PNG\"; \
             printf '\\n{ICON_B64_END}\\n'; \
           fi; \
         fi; \
         if [ -n \"$TMP_DIR\" ]; then rm -rf \"$TMP_DIR\"; fi"
    )
}

/// Decodes a PNG payload emitted by `build_icon_extract_command` (strict RFC 4648, capped at 2 MiB).
pub fn parse_icon_extract_output(stdout: &str) -> Option<Vec<u8>> {
    let max_b64_len = MAX_ICON_BYTES.div_ceil(3) * 4;
    let mut collecting = false;
    let mut b64 = String::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed == ICON_B64_BEGIN {
            collecting = true;
            b64.clear();
        } else if trimmed == ICON_B64_END {
            if collecting && !b64.is_empty() {
                let bytes = decode_base64(&b64)?;
                if bytes.len() <= MAX_ICON_BYTES
                    && bytes.len() >= 8
                    && &bytes[..8] == b"\x89PNG\r\n\x1a\n"
                {
                    return Some(bytes);
                }
            }
            return None;
        } else if collecting {
            let clean_len = trimmed.bytes().filter(|b| !b.is_ascii_whitespace()).count();
            if b64.len().checked_add(clean_len)? > max_b64_len {
                return None;
            }
            for ch in trimmed.chars().filter(|c| !c.is_ascii_whitespace()) {
                b64.push(ch);
            }
        }
    }
    None
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }
    let chunks = clean.as_chunks::<4>().0;
    let mut out = Vec::with_capacity((chunks.len() * 3).min(MAX_ICON_BYTES));
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            // Two padding characters allowed only on final quartet, with zeroed trailing bits.
            if !is_last || chunk[3] != b'=' || (b & 0x0F) != 0 {
                return None;
            }
        } else {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] == b'=' {
                if !is_last || (c & 0x03) != 0 {
                    return None;
                }
            } else {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
        if out.len() > MAX_ICON_BYTES {
            return None;
        }
    }
    Some(out)
}

fn validate_png_ihdr(png_bytes: &[u8]) -> bool {
    if png_bytes.len() < 33 || png_bytes.len() > MAX_ICON_BYTES {
        return false;
    }
    if &png_bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let ihdr_len = u32::from_be_bytes([png_bytes[8], png_bytes[9], png_bytes[10], png_bytes[11]]);
    if ihdr_len != 13 || &png_bytes[12..16] != b"IHDR" {
        return false;
    }
    let w = u32::from_be_bytes([png_bytes[16], png_bytes[17], png_bytes[18], png_bytes[19]]);
    let h = u32::from_be_bytes([png_bytes[20], png_bytes[21], png_bytes[22], png_bytes[23]]);
    w > 0 && h > 0 && w <= MAX_ICON_DIM && h <= MAX_ICON_DIM
}

fn create_exclusive_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir();
    let mut attempt = 0u32;
    loop {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 64 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Converts a PNG image into `Contents/Resources/AppIcon.icns` inside `bundle_path`
/// using macOS's built-in `sips` and `iconutil` tools. Returns `Ok(true)` if created.
pub fn install_app_icon_png(bundle_path: &Path, png_bytes: &[u8]) -> io::Result<bool> {
    if !validate_png_ihdr(png_bytes) {
        return Ok(false);
    }
    let work_dir = create_exclusive_temp_dir("cowsh-icon")?;
    let _cleanup = TempDirGuard(work_dir.clone());
    let iconset_dir = work_dir.join("AppIcon.iconset");
    fs::create_dir(&iconset_dir)?;
    let src_png = work_dir.join("source.png");
    fs::write(&src_png, png_bytes)?;

    let sizes: &[(&str, &str)] = &[
        ("16", "icon_16x16.png"),
        ("32", "icon_16x16@2x.png"),
        ("32", "icon_32x32.png"),
        ("64", "icon_32x32@2x.png"),
        ("128", "icon_128x128.png"),
        ("256", "icon_128x128@2x.png"),
        ("256", "icon_256x256.png"),
        ("512", "icon_256x256@2x.png"),
        ("512", "icon_512x512.png"),
        ("1024", "icon_512x512@2x.png"),
    ];
    let mut sips_ok = true;
    for &(px, fname) in sizes {
        let out_file = iconset_dir.join(fname);
        let status = Command::new("/usr/bin/sips")
            .args(["-z", px, px])
            .arg(&src_png)
            .arg("--out")
            .arg(&out_file)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            sips_ok = false;
            break;
        }
    }

    let mut created = false;
    if sips_ok {
        let contents_dir = bundle_path.join("Contents");
        ensure_real_dir(&contents_dir)?;
        let resources_dir = contents_dir.join("Resources");
        ensure_real_dir(&resources_dir)?;
        let icns_path = resources_dir.join("AppIcon.icns");
        ensure_not_symlink(&icns_path)?;
        let status = Command::new("/usr/bin/iconutil")
            .args(["-c", "icns", "-o"])
            .arg(&icns_path)
            .arg(&iconset_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if matches!(status, Ok(s) if s.success()) && icns_path.is_file() {
            created = true;
        }
    }

    Ok(created)
}

/// Resolves the host macOS IANA timezone name (for example `Asia/Kolkata`) from `/etc/localtime`.
pub fn host_iana_timezone() -> Option<String> {
    let target = fs::read_link("/etc/localtime").ok()?;
    let target_str = target.to_string_lossy();
    let (_, tz) = target_str.split_once("zoneinfo/")?;
    let tz = tz.trim().trim_start_matches('/');
    if tz.is_empty()
        || tz
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || !tz
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b'.'))
    {
        return None;
    }
    Some(tz.to_owned())
}

fn registry_path(store: &Store) -> PathBuf {
    store.apps_dir().join("apps.json")
}

/// Loads all registered macOS `.app` launchers from `$COWSH_HOME/apps/apps.json`.
pub fn load_registry(store: &Store) -> io::Result<BTreeMap<String, AppSpec>> {
    let path = registry_path(store);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid apps registry `{}`: {e}", path.display()),
        )
    })
}

fn save_registry_locked(store: &Store, map: &BTreeMap<String, AppSpec>) -> io::Result<()> {
    let dir = store.apps_dir();
    let path = registry_path(store);
    let bytes = serde_json::to_vec_pretty(map)
        .map_err(|e| io::Error::other(format!("serialize apps registry: {e}")))?;
    write_file_atomic_exclusive(&dir, "apps.json", &bytes, &path, 0o600)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if !(ch == '\t'
            || ch == '\n'
            || ch == '\r'
            || (0x20..=0xD7FF).contains(&code)
            || (0xE000..=0xFFFD).contains(&code)
            || (0x10000..=0x10FFFF).contains(&code))
        {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_info_plist(spec: &AppSpec, has_icon: bool) -> String {
    let bundle_id = format!("in.suhaib.cowsh.app.{}", spec.slug);
    let name_xml = xml_escape(&spec.name);
    let id_xml = xml_escape(&bundle_id);
    let version = env!("CARGO_PKG_VERSION");
    let icon_entry = if has_icon {
        "    <key>CFBundleIconFile</key>\n    <string>AppIcon</string>\n"
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>launcher</string>
{icon_entry}    <key>CFBundleIdentifier</key>
    <string>{id_xml}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>{name_xml}</string>
    <key>CFBundleDisplayName</key>
    <string>{name_xml}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>LSMinimumSystemVersion</key>
    <string>15.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
"#
    )
}

fn strip_control_chars(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

fn render_launcher_script(spec: &AppSpec, cowsh_bin: &Path) -> String {
    let bin_quoted = shell_single_quote(&cowsh_bin.display().to_string());
    let slug_quoted = shell_single_quote(&spec.slug);
    let safe_name = strip_control_chars(&spec.name);
    let safe_snap = strip_control_chars(&spec.snapshot);
    let header = format!(
        "#!/bin/sh\n\
         {APP_LAUNCHER_MARKER}\n\
         # App: {safe_name} (snapshot: {safe_snap})\n\
         export PATH=\"/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:${{PATH:-}}\"\n\
         if [ -z \"${{COWSH_BIN:-}}\" ]; then\n\
           COWSH_BIN={bin_quoted}\n\
         fi\n\
         if [ ! -x \"$COWSH_BIN\" ]; then\n\
           COWSH_BIN=\"$(command -v cowsh 2>/dev/null || echo cowsh)\"\n\
         fi\n\
         if [ $# -gt 0 ]; then\n\
           case \"$1\" in\n\
             -psn_*) shift ;;\n\
           esac\n\
         fi\n"
    );
    if spec.terminal {
        format!(
            "{header}\
             if [ -t 0 ] && [ -t 1 ]; then\n\
               exec \"$COWSH_BIN\" app launch {slug_quoted} -- \"$@\"\n\
             fi\n\
             _sq() {{\n\
               _s=$(printf '%sX' \"$1\" | sed \"s/'/'\\\\\\\\''/g\")\n\
               printf \"'%s'\" \"${{_s%X}}\"\n\
             }}\n\
             _CMD=\"$(_sq \"$COWSH_BIN\") app launch {slug_quoted}\"\n\
             if [ $# -gt 0 ]; then\n\
               _CMD=\"$_CMD --\"\n\
               for _arg in \"$@\"; do\n\
                 _CMD=\"$_CMD $(_sq \"$_arg\")\"\n\
               done\n\
             fi\n\
             exec /usr/bin/osascript -e 'on run argv' \\\n\
               -e 'set cmd to item 1 of argv' \\\n\
               -e 'tell application \"Terminal\"' \\\n\
               -e '  activate' \\\n\
               -e '  do script cmd' \\\n\
               -e 'end tell' \\\n\
               -e 'end run' \"$_CMD\"\n"
        )
    } else if !spec.gui {
        format!("{header}exec \"$COWSH_BIN\" app launch {slug_quoted} -- \"$@\"\n")
    } else {
        let name_quoted = shell_single_quote(&safe_name);
        let snap_quoted = shell_single_quote(&safe_snap);
        format!(
            "{header}\
             if [ ! -t 2 ]; then\n\
               LOG_DIR=\"${{COWSH_HOME:-$HOME/.cowsh}}/apps/{slug}\"\n\
               LOG_FILE=\"$LOG_DIR/launch.log\"\n\
               mkdir -p \"$LOG_DIR\" 2>/dev/null || true\n\
               if [ -f \"$LOG_FILE\" ]; then\n\
                 _SZ=$(wc -c < \"$LOG_FILE\" 2>/dev/null || echo 0)\n\
                 if [ \"$_SZ\" -gt 1048576 ]; then mv -f \"$LOG_FILE\" \"$LOG_FILE.1\" 2>/dev/null || true; fi\n\
               fi\n\
               printf '\\n=== [%s] launch %s (snapshot: %s) ===\\n' \"$(date '+%Y-%m-%d %H:%M:%S')\" {name_quoted} {snap_quoted} >>\"$LOG_FILE\" 2>/dev/null || true\n\
               START_TS=\"$(date +%s 2>/dev/null || echo 0)\"\n\
               \"$COWSH_BIN\" app launch {slug_quoted} -- \"$@\" >>\"$LOG_FILE\" 2>&1\n\
               RC=$?\n\
               END_TS=\"$(date +%s 2>/dev/null || echo 0)\"\n\
               ELAPSED=$((END_TS - START_TS))\n\
               if [ \"$RC\" -ne 0 ] && [ \"$ELAPSED\" -lt 10 ]; then\n\
                 TAIL=\"$(tail -n 12 \"$LOG_FILE\" 2>/dev/null | tr '\\r' ' ')\"\n\
                 /usr/bin/osascript -e 'on run argv' \\\n\
                   -e 'set appName to item 1 of argv' \\\n\
                   -e 'set slug to item 2 of argv' \\\n\
                   -e 'set rc to item 3 of argv' \\\n\
                   -e 'set tailText to item 4 of argv' \\\n\
                   -e 'set msg to appName & \" exited immediately (code \" & rc & \").\" & return & return & \"Try in Terminal:\" & return & \"  cowsh app doctor \" & slug & return & \"  cowsh app repair \" & slug & return & \"  cowsh app launch \" & slug & \" --x11\"' \\\n\
                   -e 'if length of tailText > 0 then set msg to msg & return & return & \"Recent log:\" & return & tailText' \\\n\
                   -e 'display dialog msg with title \"cowsh: \" & appName & \" failed to start\" buttons {{\"OK\"}} default button \"OK\" with icon caution' \\\n\
                   -e 'end run' {name_quoted} {slug_quoted} \"$RC\" \"$TAIL\" >/dev/null 2>&1 || true\n\
               fi\n\
               exit \"$RC\"\n\
             fi\n\
             exec \"$COWSH_BIN\" app launch {slug_quoted} -- \"$@\"\n",
            slug = spec.slug
        )
    }
}

/// Writes the native macOS `.app` bundle on disk and registers `spec` in `$COWSH_HOME/apps/apps.json`.
pub fn install_app(store: &Store, spec: AppSpec, cowsh_bin: &Path) -> io::Result<AppSpec> {
    install_app_with_icon(store, spec, cowsh_bin, None)
}

/// Writes the native macOS `.app` bundle on disk (optionally embedding a PNG icon converted
/// to `AppIcon.icns`) and registers `spec` in `$COWSH_HOME/apps/apps.json`.
pub fn install_app_with_icon(
    store: &Store,
    spec: AppSpec,
    cowsh_bin: &Path,
    icon_png: Option<&[u8]>,
) -> io::Result<AppSpec> {
    validate_app_slug(&spec.slug)?;
    validate_name(&spec.snapshot)?;
    if !spec.guest_home.starts_with('/') || spec.guest_home.chars().any(|c| c.is_control()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("guest home path `{}` must be absolute", spec.guest_home),
        ));
    }
    let has_app_ext = spec
        .bundle_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"));
    if !has_app_ext {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "bundle path `{}` must end with .app",
                spec.bundle_path.display()
            ),
        ));
    }

    let _lock = AppsLock::acquire(&store.apps_dir())?;
    let mut reg = load_registry(store)?;
    if let Some(conflict) = reg
        .keys()
        .find(|k| k.as_str() != spec.slug && k.eq_ignore_ascii_case(&spec.slug))
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "app slug `{}` collides with existing `{conflict}` on case-insensitive filesystems",
                spec.slug
            ),
        ));
    }

    // Refuse to overwrite any existing bundle that is not a verified cowsh .app bundle.
    match fs::symlink_metadata(&spec.bundle_path) {
        Ok(_) => {
            if !is_cowsh_app_bundle(&spec.bundle_path) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to overwrite non-cowsh app bundle at {}",
                        spec.bundle_path.display()
                    ),
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = spec.bundle_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::create_dir(&spec.bundle_path)?;
        }
        Err(e) => return Err(e),
    }

    let contents_dir = spec.bundle_path.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    let resources_dir = contents_dir.join("Resources");
    let plist_path = contents_dir.join("Info.plist");
    let launcher_path = macos_dir.join("launcher");
    let icns_path = resources_dir.join("AppIcon.icns");

    ensure_real_dir(&contents_dir)?;
    ensure_real_dir(&macos_dir)?;
    ensure_not_symlink(&resources_dir)?;
    if resources_dir.symlink_metadata().is_ok() {
        ensure_real_dir(&resources_dir)?;
    }
    ensure_not_symlink(&plist_path)?;
    ensure_not_symlink(&launcher_path)?;
    ensure_not_symlink(&icns_path)?;

    let mut has_icon = fs::symlink_metadata(&icns_path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false);
    if let Some(png) = icon_png
        && let Ok(true) = install_app_icon_png(&spec.bundle_path, png)
    {
        has_icon = true;
    }

    write_file_atomic_exclusive(
        &contents_dir,
        "Info.plist",
        render_info_plist(&spec, has_icon).as_bytes(),
        &plist_path,
        0o644,
    )?;
    write_file_atomic_exclusive(
        &macos_dir,
        "launcher",
        render_launcher_script(&spec, cowsh_bin).as_bytes(),
        &launcher_path,
        0o755,
    )?;

    if has_icon {
        let _ = Command::new("/usr/bin/touch")
            .arg(&spec.bundle_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    reg.insert(spec.slug.clone(), spec.clone());
    save_registry_locked(store, &reg)?;
    Ok(spec)
}

/// Returns `true` if `bundle_path` is a real directory `.app` bundle generated by `cowsh app`.
pub fn is_cowsh_app_bundle(bundle_path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(bundle_path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    let contents = bundle_path.join("Contents");
    let Ok(cmeta) = fs::symlink_metadata(&contents) else {
        return false;
    };
    if cmeta.file_type().is_symlink() || !cmeta.is_dir() {
        return false;
    }
    let macos = contents.join("MacOS");
    let Ok(mmeta) = fs::symlink_metadata(&macos) else {
        return false;
    };
    if mmeta.file_type().is_symlink() || !mmeta.is_dir() {
        return false;
    }
    let launcher_path = macos.join("launcher");
    let Ok(lmeta) = fs::symlink_metadata(&launcher_path) else {
        return false;
    };
    if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
        return false;
    }
    let Ok(file) = File::open(&launcher_path) else {
        return false;
    };
    let mut header = Vec::new();
    if file
        .take(APP_HEADER_READ_LIMIT)
        .read_to_end(&mut header)
        .is_err()
    {
        return false;
    }
    header.starts_with(APP_LAUNCHER_HEADER.as_bytes())
}

/// Discovers all `cowsh`-managed `.app` bundles belonging to `store` (and, when
/// `include_default_dir` is true, any orphaned marked `.app` bundles under
/// `default_apps_bundle_dir()`, `/Applications`, and `~/Applications/cowsh Apps`).
/// Non-cowsh `.app` bundles are strictly ignored.
pub fn collect_uninstall_app_bundles(store: &Store, include_default_dir: bool) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };

    if let Ok(specs) = list_apps(store) {
        for spec in specs {
            if is_cowsh_app_bundle(&spec.bundle_path) {
                push_unique(spec.bundle_path);
            }
        }
    }

    if include_default_dir {
        let mut scan_dirs = Vec::new();
        if let Ok(default_dir) = default_apps_bundle_dir() {
            scan_dirs.push(default_dir);
        }
        let sys_apps = PathBuf::from("/Applications");
        if !scan_dirs.contains(&sys_apps) {
            scan_dirs.push(sys_apps);
        }
        if let Ok(user_apps) = fallback_user_apps_dir()
            && !scan_dirs.contains(&user_apps)
        {
            scan_dirs.push(user_apps);
        }
        for dir in scan_dirs {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("app")
                    && is_cowsh_app_bundle(&path)
                {
                    push_unique(path);
                }
            }
        }
    }

    candidates.sort();
    candidates
}

fn remove_empty_cowsh_apps_dir(dir: &Path) {
    if dir.file_name().and_then(|s| s.to_str()) != Some("cowsh Apps") {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut remaining = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str() != Some(".DS_Store") {
            return;
        }
        remaining.push(entry.path());
    }
    for ds_store in remaining {
        let _ = fs::remove_file(ds_store);
    }
    let _ = fs::remove_dir(dir);
}

fn make_bundle_writable(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                make_bundle_writable(&entry.path());
            }
        }
    } else {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

fn remove_bundle_dir_force(bundle: &Path) -> io::Result<()> {
    match fs::remove_dir_all(bundle) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            make_bundle_writable(bundle);
            fs::remove_dir_all(bundle)
        }
        Err(err) => Err(err),
    }
}

/// Removes all `cowsh`-managed `.app` bundles for `store`, clears `apps.json`, and
/// removes any now-empty `"cowsh Apps"` folder. Returns the removed `.app` bundle paths.
pub fn remove_all_apps(store: &Store, include_default_dir: bool) -> io::Result<Vec<PathBuf>> {
    let bundles = collect_uninstall_app_bundles(store, include_default_dir);
    let mut removed = Vec::new();
    let mut parent_dirs = Vec::new();

    for bundle in bundles {
        if let Some(parent) = bundle.parent()
            && !parent_dirs.contains(&parent.to_path_buf())
        {
            parent_dirs.push(parent.to_path_buf());
        }
        // Re-verify immediately before removal to minimize TOCTOU window.
        if !is_cowsh_app_bundle(&bundle) {
            continue;
        }
        match remove_bundle_dir_force(&bundle) {
            Ok(()) => removed.push(bundle),
            Err(err) => {
                eprintln!(
                    "Warning: could not remove app bundle {}: {err}",
                    bundle.display()
                );
            }
        }
    }

    if include_default_dir {
        if let Ok(default_dir) = default_apps_bundle_dir()
            && !parent_dirs.contains(&default_dir)
        {
            parent_dirs.push(default_dir);
        }
        if let Ok(user_apps) = fallback_user_apps_dir()
            && !parent_dirs.contains(&user_apps)
        {
            parent_dirs.push(user_apps);
        }
    }
    for dir in parent_dirs {
        remove_empty_cowsh_apps_dir(&dir);
    }

    if store.apps_dir().is_dir() {
        let _lock = AppsLock::acquire(&store.apps_dir())?;
        let reg_file = registry_path(store);
        if reg_file.exists() {
            let _ = fs::remove_file(reg_file);
        }
    }

    Ok(removed)
}

/// Removes a registered app and safely deletes its `.app` bundle if it carries `APP_LAUNCHER_MARKER`.
pub fn remove_app(store: &Store, slug: &str) -> io::Result<bool> {
    validate_app_slug(slug)?;
    if !store.apps_dir().is_dir() {
        return Ok(false);
    }
    let _lock = AppsLock::acquire(&store.apps_dir())?;
    let mut reg = load_registry(store)?;
    let Some(spec) = reg.get(slug).cloned() else {
        return Ok(false);
    };
    if is_cowsh_app_bundle(&spec.bundle_path) {
        remove_bundle_dir_force(&spec.bundle_path)?;
        if let Some(parent) = spec.bundle_path.parent() {
            remove_empty_cowsh_apps_dir(parent);
        }
    } else if fs::symlink_metadata(&spec.bundle_path).is_ok() {
        eprintln!(
            "Warning: refusing to remove non-cowsh app bundle at {}",
            spec.bundle_path.display()
        );
    }
    reg.remove(slug);
    save_registry_locked(store, &reg)?;
    Ok(true)
}

/// Lists all registered macOS `.app` launchers sorted by slug.
pub fn list_apps(store: &Store) -> io::Result<Vec<AppSpec>> {
    Ok(load_registry(store)?.into_values().collect())
}

/// Loads a single registered app by exact slug.
pub fn get_app(store: &Store, slug: &str) -> io::Result<Option<AppSpec>> {
    validate_app_slug(slug)?;
    Ok(load_registry(store)?.remove(slug))
}

/// Resolves a registered app by exact slug, case-insensitive slug, display name
/// (e.g. `Remmina`), or reverse-DNS short name (e.g. `remmina` -> `org-remmina-remmina`).
pub fn resolve_app(store: &Store, query: &str) -> io::Result<Option<AppSpec>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let reg = load_registry(store)?;
    if let Some(spec) = reg.get(q) {
        return Ok(Some(spec.clone()));
    }
    let pick_unique = |matches: Vec<&AppSpec>| -> io::Result<Option<AppSpec>> {
        match matches.len() {
            0 => Ok(None),
            1 => Ok(Some(matches[0].clone())),
            _ => {
                let slugs: Vec<&str> = matches.iter().map(|s| s.slug.as_str()).collect();
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "ambiguous app `{q}`; matches multiple apps: {}",
                        slugs.join(", ")
                    ),
                ))
            }
        }
    };
    let by_slug_ci: Vec<&AppSpec> = reg
        .values()
        .filter(|s| s.slug.eq_ignore_ascii_case(q))
        .collect();
    if let Some(found) = pick_unique(by_slug_ci)? {
        return Ok(Some(found));
    }
    let by_name: Vec<&AppSpec> = reg
        .values()
        .filter(|s| s.name.eq_ignore_ascii_case(q))
        .collect();
    if let Some(found) = pick_unique(by_name)? {
        return Ok(Some(found));
    }
    let by_short: Vec<&AppSpec> = reg
        .values()
        .filter(|s| {
            s.slug
                .rsplit('-')
                .next()
                .is_some_and(|tail| tail.eq_ignore_ascii_case(q))
                || s.desktop_id
                    .as_deref()
                    .and_then(|d| Path::new(d).file_stem().and_then(|st| st.to_str()))
                    .and_then(|st| st.rsplit('.').next())
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(q))
        })
        .collect();
    pick_unique(by_short)
}

fn format_quoted_command(envs: &[String], argv: &[String]) -> String {
    let mut parts = Vec::with_capacity(envs.len() + argv.len() + 1);
    if !envs.is_empty() {
        parts.push("env".to_owned());
        for kv in envs {
            parts.push(shell_single_quote(kv));
        }
    }
    for tok in argv {
        parts.push(shell_single_quote(tok));
    }
    parts.join(" ")
}

fn prepare_app_argv(
    spec: &AppSpec,
    host_home: Option<&Path>,
    raw_args: &[String],
    inject_no_sandbox: bool,
) -> io::Result<(Vec<String>, Vec<String>)> {
    let (envs, mut argv) = tokenize_desktop_exec(&spec.exec)?;
    if inject_no_sandbox {
        let mut insert_at = 1usize;
        for flag in ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"] {
            if !argv[1..].iter().any(|t| t == flag) {
                argv.insert(insert_at, flag.to_owned());
                insert_at += 1;
            }
        }
    }
    for arg in raw_args {
        let rewritten = if let Some(home) = host_home {
            rewrite_host_arg(arg, home, &spec.guest_home)
        } else {
            arg.clone()
        };
        argv.push(rewritten);
    }
    Ok((envs, argv))
}

/// Builds the guest shell command to execute `spec` with optional host file arguments rewritten
/// into `spec.guest_home`. Every token is safely tokenized and single-quoted.
pub fn build_app_guest_command(
    spec: &AppSpec,
    host_home: Option<&Path>,
    raw_args: &[String],
) -> String {
    match prepare_app_argv(spec, host_home, raw_args, false) {
        Ok((envs, argv)) => format_quoted_command(&envs, &argv),
        Err(_) => "echo 'cowsh-app: rejected unsafe Exec line' >&2; exit 1".to_owned(),
    }
}

fn exec_basename(exec: &str) -> Option<String> {
    let (_, argv) = tokenize_desktop_exec(exec).ok()?;
    let bin = argv.first()?;
    let base = Path::new(bin)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(bin);
    Some(base.to_ascii_lowercase())
}

fn is_chromium_or_electron(bin: &str) -> bool {
    matches!(
        bin,
        "chromium"
            | "chromium-browser"
            | "google-chrome"
            | "google-chrome-stable"
            | "google-chrome-beta"
            | "google-chrome-unstable"
            | "brave"
            | "brave-browser"
            | "microsoft-edge"
            | "microsoft-edge-stable"
            | "code"
            | "code-insiders"
            | "codium"
            | "cursor"
            | "obsidian"
            | "discord"
            | "slack"
            | "spotify"
            | "signal-desktop"
            | "element-desktop"
            | "electron"
            | "vivaldi"
            | "vivaldi-stable"
            | "opera"
            | "atom"
            | "postman"
            | "insomnia"
            | "notion"
    )
}

fn is_vlc_binary(bin: &str) -> bool {
    matches!(bin, "vlc" | "cvlc" | "qvlc" | "svlc" | "nvlc" | "rvlc")
}

/// Builds the complete launch plan (guest shell command + VirtIO-fs mount) for `spec`,
/// automatically configuring Wayland/X11 fallback env vars, software GL, D-Bus, machine-id,
/// root-safe Chromium/VLC workarounds, host timezone, and per-app persistent `$HOME`.
pub fn build_app_launch_plan(
    store: &Store,
    spec: &AppSpec,
    host_home: Option<&Path>,
    raw_args: &[String],
) -> io::Result<AppLaunchPlan> {
    build_app_launch_plan_with_options(
        store,
        spec,
        host_home,
        raw_args,
        &AppLaunchOptions::default(),
    )
}

/// Builds the complete launch plan for `spec` with explicit runtime overrides (`--x11`,
/// `--wayland`, `--no-sandbox`, `--software-gl`, `--verbose`).
pub fn build_app_launch_plan_with_options(
    store: &Store,
    spec: &AppSpec,
    host_home: Option<&Path>,
    raw_args: &[String],
    opts: &AppLaunchOptions,
) -> io::Result<AppLaunchPlan> {
    let mut mount: Option<HostMount> = None;
    let mut guest_app_home: Option<String> = None;
    let mut host_home_mounted = false;

    if spec.persist {
        let state_home = app_state_home(store, &spec.slug)?;
        fs::create_dir_all(&state_home)?;
        let mapped_inside_host_home = if spec.mount_home
            && let Some(hh) = host_home
            && let Ok(canon_state) = fs::canonicalize(&state_home)
            && let Ok(canon_hh) = fs::canonicalize(hh)
            && let Ok(rel) = canon_state.strip_prefix(&canon_hh)
        {
            Some((hh.to_path_buf(), rel.to_path_buf()))
        } else if spec.mount_home
            && let Some(hh) = host_home
            && let Ok(rel) = state_home.strip_prefix(hh)
        {
            Some((hh.to_path_buf(), rel.to_path_buf()))
        } else {
            None
        };
        if let Some((hh, rel)) = mapped_inside_host_home {
            let base = spec.guest_home.trim_end_matches('/');
            guest_app_home = Some(format!("{base}/{}", rel.to_string_lossy()));
            mount = Some(HostMount::new(hh, spec.guest_home.clone()));
            host_home_mounted = true;
        } else {
            guest_app_home = Some(DEFAULT_APP_STATE_GUEST_HOME.to_owned());
            mount = Some(HostMount::new(state_home, DEFAULT_APP_STATE_GUEST_HOME));
        }
    } else if spec.mount_home
        && let Some(hh) = host_home
    {
        mount = Some(HostMount::new(hh.to_path_buf(), spec.guest_home.clone()));
        host_home_mounted = true;
    }

    let mut setup_parts = vec!["export PATH=\"$PATH:/usr/local/games:/usr/games\"".to_owned()];
    if spec.gui {
        match opts.backend {
            AppBackend::Auto => {
                setup_parts.push(
                    "export MOZ_ENABLE_WAYLAND=1 GDK_BACKEND=wayland,x11 QT_QPA_PLATFORM='wayland;xcb' SDL_VIDEODRIVER=wayland,x11 ELECTRON_OZONE_PLATFORM_HINT=auto XDG_SESSION_TYPE=wayland".to_owned(),
                );
            }
            AppBackend::Wayland => {
                setup_parts.push(
                    "export MOZ_ENABLE_WAYLAND=1 GDK_BACKEND=wayland QT_QPA_PLATFORM=wayland SDL_VIDEODRIVER=wayland ELECTRON_OZONE_PLATFORM_HINT=wayland XDG_SESSION_TYPE=wayland".to_owned(),
                );
            }
            AppBackend::X11 => {
                setup_parts.push(
                    "unset WAYLAND_DISPLAY MOZ_ENABLE_WAYLAND; export GDK_BACKEND=x11 QT_QPA_PLATFORM=xcb SDL_VIDEODRIVER=x11 ELECTRON_OZONE_PLATFORM_HINT=x11 XDG_SESSION_TYPE=x11 DISPLAY=\"${DISPLAY:-:0}\"".to_owned(),
                );
            }
        }
    }
    if spec.gui || opts.software_gl {
        setup_parts.push(
            "export LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe MESA_LOADER_DRIVER_OVERRIDE=llvmpipe GSK_RENDERER=cairo WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DISABLE_COMPOSITING_MODE=1 QT_QUICK_BACKEND=software QT_XCB_GL_INTEGRATION=none ELECTRON_DISABLE_GPU=1 LIBVA_DRIVER_NAME=dummy".to_owned(),
        );
    }
    if spec.gui {
        // Ensure /etc/machine-id exists atomically (world-readable) for D-Bus, GTK, Chromium, and Qt apps.
        setup_parts.push(
            "if [ ! -s /etc/machine-id ] && [ -r /proc/sys/kernel/random/uuid ]; then _mid=$(mktemp /etc/.machine-id.XXXXXX 2>/dev/null || true); if [ -n \"$_mid\" ]; then tr -d '-' < /proc/sys/kernel/random/uuid > \"$_mid\" 2>/dev/null && chmod 644 \"$_mid\" 2>/dev/null && mv -f \"$_mid\" /etc/machine-id 2>/dev/null || rm -f \"$_mid\"; fi; if [ -d /var/lib/dbus ] && [ ! -e /var/lib/dbus/machine-id ]; then ln -sf /etc/machine-id /var/lib/dbus/machine-id 2>/dev/null || true; fi; fi".to_owned(),
        );
        // Wait briefly for Xwayland socket if DISPLAY is advertised so X11 apps don't race startup.
        setup_parts.push(
            "if [ -n \"${DISPLAY:-}\" ] && [ ! -S /tmp/.X11-unix/X0 ]; then _i=0; while [ \"$_i\" -lt 10 ] && [ ! -S /tmp/.X11-unix/X0 ]; do sleep 0.05 2>/dev/null || break; _i=$((_i + 1)); done; fi".to_owned(),
        );
    }
    if let Some(tz) = host_iana_timezone() {
        setup_parts.push(format!("export TZ={}", shell_single_quote(&tz)));
    }
    if let Some(ref app_home) = guest_app_home {
        let q = shell_single_quote(app_home);
        setup_parts.push(format!(
            "mkdir -p {q}/.config {q}/.local/share {q}/.cache && export HOME={q} XDG_CONFIG_HOME={q}/.config XDG_DATA_HOME={q}/.local/share XDG_CACHE_HOME={q}/.cache"
        ));
    }
    if let Some(ref wd) = spec.workdir {
        let trimmed = wd.trim();
        if !trimmed.is_empty() {
            setup_parts.push(format!(
                "cd {} 2>/dev/null || true",
                shell_single_quote(trimmed)
            ));
        }
    }

    let bin = exec_basename(&spec.exec);
    let needs_no_sandbox = opts.no_sandbox || bin.as_deref().is_some_and(is_chromium_or_electron);
    let (envs, argv) = prepare_app_argv(
        spec,
        if host_home_mounted { host_home } else { None },
        raw_args,
        needs_no_sandbox,
    )?;
    let exec_cmd = format_quoted_command(&envs, &argv);

    let is_vlc = bin.as_deref().is_some_and(is_vlc_binary);
    if opts.verbose {
        let cmd_q = shell_single_quote(&exec_cmd);
        setup_parts.push(format!(
            "echo \"[cowsh-app] WAYLAND_DISPLAY=${{WAYLAND_DISPLAY:-}} DISPLAY=${{DISPLAY:-}} GDK_BACKEND=${{GDK_BACKEND:-}} QT_QPA_PLATFORM=${{QT_QPA_PLATFORM:-}} HOME=${{HOME:-}}\" >&2; echo \"[cowsh-app] exec: \"{} >&2",
            cmd_q
        ));
    }

    let final_exec = if is_vlc {
        // NOTE: Do NOT chmod 755 /run/cowsh or chmod 666 /run/cowsh/wayland-0 — the guest
        // compositor keeps its socket restricted (0o700/0o600). Drop to `nobody` when possible
        // and let VLC surface a clear permission diagnostic if the socket is restricted.
        let inner = shell_single_quote(&exec_cmd);
        format!(
            "if [ \"$(id -u 2>/dev/null || echo 1)\" = 0 ] && command -v su >/dev/null 2>&1 && id nobody >/dev/null 2>&1; then if [ -S /run/cowsh/wayland-0 ] && ! su -s /bin/sh nobody -c 'test -w /run/cowsh/wayland-0' 2>/dev/null; then echo '[cowsh-app] warning: /run/cowsh/wayland-0 is restricted (0600); VLC dropped to nobody may require --x11' >&2; fi; exec su -s /bin/sh nobody -c {inner}; else exec {exec_cmd}; fi"
        )
    } else if spec.gui {
        let env_prefix = if envs.is_empty() {
            String::new()
        } else {
            let mut ep = String::from("env ");
            for kv in &envs {
                ep.push_str(&shell_single_quote(kv));
                ep.push(' ');
            }
            ep
        };
        let bin_and_args = format_quoted_command(&[], &argv);
        format!(
            "if [ -z \"${{DBUS_SESSION_BUS_ADDRESS:-}}\" ] && command -v dbus-run-session >/dev/null 2>&1; then exec {env_prefix}dbus-run-session -- {bin_and_args}; else exec {exec_cmd}; fi"
        )
    } else {
        format!("exec {exec_cmd}")
    };

    let command = if setup_parts.is_empty() {
        final_exec
    } else {
        format!("{}; {final_exec}", setup_parts.join("; "))
    };

    Ok(AppLaunchPlan { command, mount })
}

/// Builds a read-only diagnostic shell command to inspect why a registered app may fail to launch.
pub fn build_app_doctor_command(spec: &AppSpec) -> String {
    let raw_first = tokenize_desktop_exec(&spec.exec)
        .ok()
        .and_then(|(_, argv)| argv.into_iter().next())
        .unwrap_or_default();
    let bin = Path::new(&raw_first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&raw_first)
        .to_ascii_lowercase();
    let raw_first_q = shell_single_quote(&raw_first);
    let bin_q = shell_single_quote(&bin);
    let exec_q = shell_single_quote(&spec.exec);
    format!(
        "export PATH=\"$PATH:/usr/local/games:/usr/games\"\n\
         echo '=== Executable ==='\n\
         echo \"exec: \"{exec_q}\n\
         BIN_PATH=\"$(command -v {raw_first_q} 2>/dev/null || command -v {bin_q} 2>/dev/null || true)\"\n\
         if [ -n \"$BIN_PATH\" ]; then\n\
           echo \"ok: found at $BIN_PATH\"\n\
           if command -v ldd >/dev/null 2>&1; then\n\
             MISSING=\"$(ldd \"$BIN_PATH\" 2>/dev/null | grep 'not found' || true)\"\n\
             if [ -n \"$MISSING\" ]; then\n\
               echo 'ERROR: missing shared libraries:'\n\
               printf '%s\\n' \"$MISSING\"\n\
             else\n\
               echo 'ok: shared libraries resolved (or script wrapper)'\n\
             fi\n\
           fi\n\
         else\n\
           echo \"ERROR: executable not found in PATH: \"{raw_first_q}\n\
         fi\n\
         echo '=== GUI Runtime ==='\n\
         if [ -x /usr/bin/Xwayland ]; then echo 'ok: Xwayland installed (/usr/bin/Xwayland)'; else echo 'WARN: Xwayland not installed (X11-only apps will fail; run cowsh app repair)'; fi\n\
         if command -v dbus-run-session >/dev/null 2>&1; then echo 'ok: dbus-run-session available'; else echo 'WARN: dbus-run-session missing (GTK/Electron/Qt apps may hang or crash; run cowsh app repair)'; fi\n\
         if [ -s /etc/machine-id ]; then echo 'ok: /etc/machine-id present'; else echo 'WARN: /etc/machine-id missing (auto-bootstrapped on launch or run cowsh app repair)'; fi\n\
         if find /usr/lib /lib -name 'swrast_dri.so' -o -name 'libEGL_mesa.so*' 2>/dev/null | head -n 1 | grep -q .; then echo 'ok: Mesa software GL libraries present'; else echo 'WARN: Mesa software GL (swrast/EGL) not found (run cowsh app repair)'; fi\n\
         if find /usr/lib /lib -name '*qwayland*' 2>/dev/null | head -n 1 | grep -q .; then echo 'ok: Qt Wayland plugin present'; else echo 'info: Qt Wayland plugin not installed (Qt apps will fall back to Xwayland if installed)'; fi\n\
         if command -v fc-list >/dev/null 2>&1; then\n\
           FC=\"$(fc-list 2>/dev/null | wc -l | tr -d ' ')\"\n\
           echo \"fonts: $FC installed\"\n\
         else\n\
           echo 'info: fontconfig (fc-list) not installed'\n\
         fi\n\
         echo \"uid: $(id -u 2>/dev/null || echo unknown)\""
    )
}

/// Builds a shell command that installs common missing Linux GUI runtime dependencies
/// (Xwayland, D-Bus, Mesa software GL, Qt Wayland plugins, fonts, icons, and `/etc/machine-id`)
/// using whichever package manager (`apt-get`, `apk`, or `dnf`) is present in the snapshot.
pub fn build_gui_runtime_repair_command() -> &'static str {
    "if [ ! -s /etc/machine-id ] && [ -r /proc/sys/kernel/random/uuid ]; then \
       _mid=$(mktemp /etc/.machine-id.XXXXXX 2>/dev/null || true); \
       if [ -n \"$_mid\" ]; then \
         tr -d '-' < /proc/sys/kernel/random/uuid > \"$_mid\" 2>/dev/null && chmod 644 \"$_mid\" 2>/dev/null && mv -f \"$_mid\" /etc/machine-id 2>/dev/null || rm -f \"$_mid\"; \
       fi; \
       mkdir -p /var/lib/dbus 2>/dev/null || true; \
       ln -sf /etc/machine-id /var/lib/dbus/machine-id 2>/dev/null || true; \
     fi && \
     if command -v apt-get >/dev/null 2>&1; then \
       export DEBIAN_FRONTEND=noninteractive && apt-get update && \
       apt-get install -y --no-install-recommends xwayland dbus-x11 ca-certificates fonts-noto-core fonts-noto-color-emoji hicolor-icon-theme xdg-utils libgl1-mesa-dri libegl1 libegl-mesa0 libgles2 librsvg2-bin && \
       (if dpkg-query -W -f='${Status}\n' 'libqt5gui5*' 2>/dev/null | grep -q 'install ok installed'; then apt-get install -y --no-install-recommends qtwayland5 || true; fi) && \
       (if dpkg-query -W -f='${Status}\n' 'libqt6gui6*' 2>/dev/null | grep -q 'install ok installed'; then apt-get install -y --no-install-recommends qt6-wayland || true; fi); \
     elif command -v apk >/dev/null 2>&1; then \
       apk update && \
       apk add --no-cache xwayland dbus dbus-x11 ca-certificates bash font-noto font-noto-emoji hicolor-icon-theme xdg-utils mesa-dri-gallium mesa-egl mesa-gles rsvg-convert && \
       (if apk info -e qt5-qtbase-x11 >/dev/null 2>&1 || apk info -e qt5-qtbase >/dev/null 2>&1; then apk add --no-cache qt5-qtwayland || true; fi) && \
       (if apk info -e qt6-qtbase-gui >/dev/null 2>&1 || apk info -e qt6-qtbase >/dev/null 2>&1; then apk add --no-cache qt6-qtwayland || true; fi); \
     elif command -v dnf >/dev/null 2>&1; then \
       dnf install -y xorg-x11-server-Xwayland dbus-x11 ca-certificates hicolor-icon-theme xdg-utils mesa-dri-drivers mesa-libEGL mesa-libGLES librsvg2-tools && \
       (dnf install -y google-noto-sans-fonts google-noto-emoji-color-fonts || true) && \
       (if rpm -q qt5-qtbase-gui >/dev/null 2>&1; then dnf install -y qt5-qtwayland || true; fi) && \
       (if rpm -q qt6-qtbase-gui >/dev/null 2>&1; then dnf install -y qt6-qtwayland || true; fi); \
     else \
       echo 'Unsupported package manager in this snapshot (expected apt-get, apk, or dnf).' >&2; exit 1; \
     fi"
}

/// Inspects failure output from a Linux GUI app and returns actionable recovery hints.
pub fn analyze_app_failure_hints(output: &str, slug: &str) -> Vec<String> {
    let lower = output.to_ascii_lowercase();
    let mut hints = Vec::new();

    if lower.contains("cannot open display")
        || lower.contains("could not connect to display")
        || lower.contains("unable to init server")
        || lower.contains("gtk-warning") && lower.contains("cannot open display")
    {
        hints.push(format!(
            "Display/X11 error detected: run `cowsh app repair {slug}` to install Xwayland, or retry with `cowsh app launch {slug} --x11`."
        ));
    }
    if lower.contains("qt.qpa.plugin") || lower.contains("could not find the qt platform plugin") {
        hints.push(format!(
            "Qt platform plugin missing: run `cowsh app repair {slug}` (installs qtwayland + Xwayland), or try `cowsh app launch {slug} --x11`."
        ));
    }
    if lower.contains("no-sandbox")
        || lower.contains("running as root without --no-sandbox")
        || lower.contains("setuid_sandbox")
    {
        hints.push(format!(
            "Chromium/Electron root sandbox error: retry with `cowsh app launch {slug} --no-sandbox`."
        ));
    }
    if lower.contains("vlc is not supposed to be run as root") {
        hints.push(format!(
            "VLC refused root UID 0: make sure `su` and the `nobody` user exist in the snapshot, or run `cowsh app doctor {slug}`."
        ));
    }
    if lower.contains("dbus") || lower.contains("machine-id") || lower.contains("d-bus") {
        hints.push(format!(
            "D-Bus / machine-id issue detected: run `cowsh app repair {slug}` to install dbus-x11 and initialize /etc/machine-id."
        ));
    }
    if lower.contains("libgl")
        || lower.contains("egl")
        || lower.contains("gbm")
        || lower.contains("vulkan")
        || lower.contains("failed to create opengl context")
    {
        hints.push(format!(
            "OpenGL/EGL rendering error detected: run `cowsh app repair {slug}` for Mesa software GL, or retry with `cowsh app launch {slug} --x11 --software-gl`."
        ));
    }
    if lower.contains("error while loading shared libraries") {
        hints.push(format!(
            "Missing shared library detected: run `cowsh app doctor {slug}` to see the exact missing `.so` file, then install it in the snapshot."
        ));
    }
    if lower.contains("not found")
        && (lower.contains("command not found") || lower.contains("exec:"))
    {
        hints.push(format!(
            "App binary not found inside snapshot: run `cowsh app doctor {slug}` to verify the Exec path."
        ));
    }

    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cowsh-app-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_desktop_entries_and_strips_field_codes() {
        let scan = format!(
            "{DESKTOP_SCAN_BEGIN}firefox-esr.desktop\n\
             [Desktop Entry]\n\
             Type=Application\n\
             Name=Firefox ESR\n\
             Comment=Browse the Web\n\
             Exec=/usr/lib/firefox-esr/firefox-esr --new-window %u\n\
             Icon=firefox-esr\n\
             Terminal=false\n\
             Categories=Network;WebBrowser;\n\
             {DESKTOP_SCAN_END}\n\
             {DESKTOP_SCAN_BEGIN}htop.desktop\n\
             [Desktop Entry]\n\
             Type=Application\n\
             Name=Htop\n\
             Exec=htop %F\n\
             Terminal=true\n\
             Categories=System;Monitor;\n\
             {DESKTOP_SCAN_END}\n\
             {DESKTOP_SCAN_BEGIN}hidden.desktop\n\
             [Desktop Entry]\n\
             Type=Application\n\
             Name=Hidden Helper\n\
             Exec=/bin/true\n\
             NoDisplay=true\n\
             {DESKTOP_SCAN_END}\n\
             {DESKTOP_SCAN_BEGIN}link.desktop\n\
             [Desktop Entry]\n\
             Type=Link\n\
             Name=Docs\n\
             URL=https://example.com\n\
             {DESKTOP_SCAN_END}\n"
        );

        let entries = parse_desktop_scan_output(&scan);
        assert_eq!(entries.len(), 2);

        let ff = entries.iter().find(|e| e.slug == "firefox-esr").unwrap();
        assert_eq!(ff.name, "Firefox ESR");
        assert_eq!(ff.exec, "/usr/lib/firefox-esr/firefox-esr --new-window");
        assert!(!ff.terminal);
        assert_eq!(ff.categories, vec!["Network", "WebBrowser"]);

        let htop = entries.iter().find(|e| e.slug == "htop").unwrap();
        assert_eq!(htop.exec, "htop");
        assert!(htop.terminal);

        assert_eq!(clean_desktop_exec("gimp-2.10 %% %U %i"), "gimp-2.10 %");
    }

    #[test]
    fn app_bundle_creation_registry_and_safe_removal() {
        let root = temp_dir("bundle");
        let apps_dir = root.join("Applications");
        let store = Store::with_root(root.join("home"));

        let spec = AppSpec {
            slug: "xclock".to_owned(),
            name: "XClock & Friends".to_owned(),
            comment: Some("Analog clock".to_owned()),
            snapshot: "debian".to_owned(),
            exec: "/usr/bin/xclock".to_owned(),
            workdir: None,
            terminal: false,
            gui: true,
            net: true,
            mount_home: true,
            guest_home: DEFAULT_APP_GUEST_HOME.to_owned(),
            persist: true,
            bundle_path: apps_dir.join("XClock & Friends.app"),
            desktop_id: Some("xclock.desktop".to_owned()),
            categories: vec!["Utility".to_owned()],
        };

        install_app(&store, spec.clone(), Path::new("/usr/local/bin/cowsh")).unwrap();

        let plist = fs::read_to_string(spec.bundle_path.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("XClock &amp; Friends"));
        assert!(plist.contains("in.suhaib.cowsh.app.xclock"));

        let launcher = spec.bundle_path.join("Contents/MacOS/launcher");
        let script = fs::read_to_string(&launcher).unwrap();
        assert!(script.contains(APP_LAUNCHER_MARKER));
        assert!(script.contains("app launch 'xclock'"));
        let mode = fs::metadata(&launcher).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);

        let listed = list_apps(&store).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slug, "xclock");
        assert!(listed[0].persist);

        assert!(remove_app(&store, "xclock").unwrap());
        assert!(!spec.bundle_path.exists());
        assert!(list_apps(&store).unwrap().is_empty());

        // Bulk uninstall removes registered bundles and empty "cowsh Apps" dirs,
        // while preserving any foreign .app bundle without APP_LAUNCHER_MARKER.
        let cowsh_apps_dir = root.join("cowsh Apps");
        let custom_dir = root.join("CustomApps");
        let mut reg_spec = spec.clone();
        reg_spec.slug = "xeyes".to_owned();
        reg_spec.name = "XEyes".to_owned();
        reg_spec.bundle_path = cowsh_apps_dir.join("XEyes.app");
        install_app(&store, reg_spec.clone(), Path::new("/usr/local/bin/cowsh")).unwrap();

        let mut custom_spec = spec.clone();
        custom_spec.slug = "xterm".to_owned();
        custom_spec.name = "XTerm".to_owned();
        custom_spec.bundle_path = custom_dir.join("XTerm.app");
        install_app(
            &store,
            custom_spec.clone(),
            Path::new("/usr/local/bin/cowsh"),
        )
        .unwrap();

        fs::write(cowsh_apps_dir.join(".DS_Store"), b"finder").unwrap();
        let foreign_app = custom_dir.join("Foreign.app/Contents/MacOS");
        fs::create_dir_all(&foreign_app).unwrap();
        fs::write(foreign_app.join("launcher"), b"#!/bin/sh\necho foreign\n").unwrap();

        // Symlinked .app bundles must not be treated as cowsh-managed or followed.
        let sym_target = root.join("RealApp.app/Contents/MacOS");
        fs::create_dir_all(&sym_target).unwrap();
        fs::write(
            sym_target.join("launcher"),
            format!("#!/bin/sh\n{APP_LAUNCHER_MARKER}\n"),
        )
        .unwrap();
        let sym_link = custom_dir.join("Linked.app");
        std::os::unix::fs::symlink(root.join("RealApp.app"), &sym_link).unwrap();
        assert!(!is_cowsh_app_bundle(&sym_link));

        let removed = remove_all_apps(&store, false).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(!reg_spec.bundle_path.exists());
        assert!(!cowsh_apps_dir.exists());
        assert!(!custom_spec.bundle_path.exists());
        assert!(custom_dir.join("Foreign.app").exists());
        assert!(root.join("RealApp.app").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn launch_plan_supports_persistent_and_ephemeral_modes_and_reset() {
        let root = temp_dir("launch-plan");
        let fake_home = root.join("userhome");
        let store = Store::with_root(fake_home.join(".cowsh"));
        fs::create_dir_all(&fake_home).unwrap();

        let persist_spec = AppSpec {
            slug: "firefox".to_owned(),
            name: "Firefox".to_owned(),
            comment: None,
            snapshot: "alpine".to_owned(),
            exec: "firefox --no-remote".to_owned(),
            workdir: None,
            terminal: false,
            gui: true,
            net: true,
            mount_home: true,
            guest_home: DEFAULT_APP_GUEST_HOME.to_owned(),
            persist: true,
            bundle_path: root.join("Firefox.app"),
            desktop_id: Some("firefox.desktop".to_owned()),
            categories: Vec::new(),
        };

        let plan = build_app_launch_plan(&store, &persist_spec, Some(&fake_home), &[]).unwrap();
        assert!(
            plan.command
                .contains("PATH=\"$PATH:/usr/local/games:/usr/games\"")
        );
        assert!(plan.command.contains("MOZ_ENABLE_WAYLAND=1"));
        assert!(plan.command.contains("GDK_BACKEND=wayland"));
        assert!(plan.command.contains("LIBGL_ALWAYS_SOFTWARE=1"));
        assert!(
            plan.command
                .contains("HOME='/host-home/.cowsh/apps/firefox/home'")
        );
        assert!(plan.command.contains("exec 'firefox' '--no-remote'"));
        let mount = plan.mount.expect("host home mount");
        assert_eq!(mount.host_path, fake_home);
        assert_eq!(mount.guest_path, DEFAULT_APP_GUEST_HOME);
        assert!(app_state_home(&store, "firefox").unwrap().is_dir());

        // Reset removes saved state directory.
        assert!(reset_app_state(&store, "firefox").unwrap());
        assert!(!app_state_home(&store, "firefox").unwrap().exists());
        assert!(!reset_app_state(&store, "firefox").unwrap());

        // Ephemeral mode does not set persistent HOME or create state dir.
        let mut eph_spec = persist_spec.clone();
        eph_spec.persist = false;
        let eph_plan = build_app_launch_plan(&store, &eph_spec, Some(&fake_home), &[]).unwrap();
        assert!(eph_plan.command.contains("MOZ_ENABLE_WAYLAND=1"));
        assert!(!eph_plan.command.contains("XDG_CONFIG_HOME="));
        assert!(!app_state_home(&store, "firefox").unwrap().exists());

        // Persistent mode when store is outside $HOME mounts state dir directly at /app-home.
        let outside_store = Store::with_root(root.join("outside-cowsh"));
        let outside_plan =
            build_app_launch_plan(&outside_store, &persist_spec, Some(&fake_home), &[]).unwrap();
        let outside_mount = outside_plan.mount.expect("state mount");
        assert_eq!(outside_mount.guest_path, DEFAULT_APP_STATE_GUEST_HOME);
        assert!(outside_plan.command.contains("HOME='/app-home'"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn decodes_base64_png_icon_payload() {
        // Minimal 8-byte PNG header in base64: iVBORw0KGgo=
        let out = format!("{ICON_B64_BEGIN}\niVBORw0KGgo=\n{ICON_B64_END}\n");
        let bytes = parse_icon_extract_output(&out).expect("decoded png");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert!(parse_icon_extract_output("no icon here").is_none());

        let cmd = build_icon_extract_command("org.gnome.Calculator");
        assert!(cmd.contains("scalable/apps"));
        assert!(cmd.contains("rsvg-convert"));
        assert!(cmd.contains("32x32"));
        assert!(cmd.contains("find /usr/share/icons"));
    }

    #[test]
    fn resolves_apps_by_slug_display_name_and_short_reverse_dns_tail() {
        let root = temp_dir("resolve-app");
        let store = Store::with_root(root.join("home"));
        let spec = AppSpec {
            slug: "org-remmina-remmina".to_owned(),
            name: "Remmina".to_owned(),
            comment: None,
            snapshot: "alpine".to_owned(),
            exec: "remmina-file-wrapper".to_owned(),
            workdir: None,
            terminal: false,
            gui: true,
            net: true,
            mount_home: true,
            guest_home: DEFAULT_APP_GUEST_HOME.to_owned(),
            persist: true,
            bundle_path: root.join("Remmina.app"),
            desktop_id: Some("org.remmina.Remmina.desktop".to_owned()),
            categories: Vec::new(),
        };
        install_app(&store, spec, Path::new("/usr/local/bin/cowsh")).unwrap();

        assert_eq!(
            resolve_app(&store, "org-remmina-remmina")
                .unwrap()
                .unwrap()
                .slug,
            "org-remmina-remmina"
        );
        assert_eq!(
            resolve_app(&store, "remmina").unwrap().unwrap().slug,
            "org-remmina-remmina"
        );
        assert_eq!(
            resolve_app(&store, "Remmina").unwrap().unwrap().slug,
            "org-remmina-remmina"
        );
        assert!(resolve_app(&store, "nonexistent").unwrap().is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn launch_plan_supports_x11_chromium_vlc_workdir_and_dbus() {
        let root = temp_dir("compat-plan");
        let store = Store::with_root(root.join("store"));
        store.ensure().unwrap();

        let chromium = AppSpec {
            slug: "chromium".to_owned(),
            name: "Chromium".to_owned(),
            comment: None,
            snapshot: "ubuntu".to_owned(),
            exec: "/usr/bin/chromium".to_owned(),
            workdir: Some("/tmp/work".to_owned()),
            terminal: false,
            gui: true,
            net: true,
            persist: false,
            mount_home: false,
            guest_home: DEFAULT_APP_GUEST_HOME.to_owned(),
            bundle_path: root.join("Chromium.app"),
            desktop_id: None,
            categories: Vec::new(),
        };
        let auto_plan = build_app_launch_plan(&store, &chromium, None, &[]).unwrap();
        assert!(auto_plan.command.contains("GDK_BACKEND=wayland,x11"));
        assert!(auto_plan.command.contains("QT_QPA_PLATFORM='wayland;xcb'"));
        assert!(auto_plan.command.contains("LIBGL_ALWAYS_SOFTWARE=1"));
        assert!(auto_plan.command.contains("GSK_RENDERER=cairo"));
        assert!(auto_plan.command.contains("cd '/tmp/work'"));
        assert!(auto_plan.command.contains("--no-sandbox"));
        assert!(auto_plan.command.contains("--disable-gpu"));
        assert!(auto_plan.command.contains("dbus-run-session"));

        let x11_plan = build_app_launch_plan_with_options(
            &store,
            &chromium,
            None,
            &[],
            &AppLaunchOptions {
                backend: AppBackend::X11,
                no_sandbox: false,
                software_gl: true,
                verbose: true,
            },
        )
        .unwrap();
        assert!(x11_plan.command.contains("unset WAYLAND_DISPLAY"));
        assert!(x11_plan.command.contains("GDK_BACKEND=x11"));
        assert!(x11_plan.command.contains("QT_QPA_PLATFORM=xcb"));
        assert!(x11_plan.command.contains("[cowsh-app]"));

        let vlc = AppSpec {
            slug: "vlc".to_owned(),
            name: "VLC".to_owned(),
            exec: "/usr/bin/vlc".to_owned(),
            workdir: None,
            ..chromium.clone()
        };
        let vlc_plan = build_app_launch_plan(&store, &vlc, None, &[]).unwrap();
        assert!(vlc_plan.command.contains("su -s /bin/sh nobody -c"));

        // Log read & clear helpers
        assert!(read_app_log(&store, "chromium", 20).unwrap().is_none());
        let log_path = app_log_path(&store, "chromium").unwrap();
        fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        fs::write(&log_path, "line1\nline2\nline3\n").unwrap();
        assert_eq!(
            read_app_log(&store, "chromium", 2).unwrap().as_deref(),
            Some("line2\nline3")
        );
        assert!(clear_app_log(&store, "chromium").unwrap());
        assert!(read_app_log(&store, "chromium", 20).unwrap().is_none());

        // Doctor & failure hints
        let doctor_cmd = build_app_doctor_command(&chromium);
        assert!(doctor_cmd.contains("Xwayland"));
        assert!(doctor_cmd.contains("dbus-run-session"));
        let hints = analyze_app_failure_hints(
            "Gtk-WARNING: cannot open display: :0\nRunning as root without --no-sandbox",
            "chromium",
        );
        assert!(
            hints
                .iter()
                .any(|h| h.contains("cowsh app repair chromium"))
        );
        assert!(hints.iter().any(|h| h.contains("--no-sandbox")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hardening_exec_quoting_launcher_injection_bundle_bypasses_and_icons() {
        let root = temp_dir("security");
        let store = Store::with_root(root.join("store"));
        store.ensure().unwrap();

        // 1. Exec= tokenization rejects unquoted metacharacters, handles quotes & env vars,
        //    and injects Chromium flags right after the binary token.
        let (envs, argv) =
            tokenize_desktop_exec("env FOO='bar baz' \"/opt/My App/app\" \"a\\\"b\" --flag")
                .unwrap();
        assert_eq!(envs, vec!["FOO=bar baz"]);
        assert_eq!(argv, vec!["/opt/My App/app", "a\"b", "--flag"]);
        assert!(tokenize_desktop_exec("app; id").is_err());
        assert!(tokenize_desktop_exec("app $(id)").is_err());
        assert!(tokenize_desktop_exec("app | cat").is_err());
        assert!(tokenize_desktop_exec("app 'unterminated").is_err());

        let chrom = AppSpec {
            slug: "chrom-env".to_owned(),
            name: "Chrome\n# injected\r\0".to_owned(),
            comment: None,
            snapshot: "ubuntu".to_owned(),
            exec: "FOO=1 /usr/bin/chromium -- '--url=https://example.com'".to_owned(),
            workdir: None,
            terminal: false,
            gui: true,
            net: true,
            mount_home: false,
            guest_home: DEFAULT_APP_GUEST_HOME.to_owned(),
            persist: false,
            bundle_path: root.join("Chrome.app"),
            desktop_id: None,
            categories: Vec::new(),
        };
        let plan = build_app_launch_plan(&store, &chrom, None, &[]).unwrap();
        assert!(plan.command.contains("env 'FOO=1' dbus-run-session -- '/usr/bin/chromium' '--no-sandbox' '--disable-gpu' '--disable-dev-shm-usage' '--' '--url=https://example.com'"));
        assert!(!plan.command.contains("chmod 666"));

        // 2. render_launcher_script strips newlines/control chars in header and quotes $COWSH_BIN / $@ for terminal apps.
        let script = render_launcher_script(&chrom, Path::new("/opt/cow's/cowsh"));
        let header_lines: Vec<&str> = script.lines().take(4).collect();
        assert_eq!(header_lines[0], "#!/bin/sh");
        assert_eq!(header_lines[1], APP_LAUNCHER_MARKER);
        assert!(header_lines[2].starts_with("# App: Chrome# injected (snapshot: ubuntu)"));
        assert!(!header_lines[2].contains('\r'));

        let mut term_spec = chrom.clone();
        term_spec.terminal = true;
        let term_script = render_launcher_script(&term_spec, Path::new("/opt/cow's/cowsh"));
        assert!(term_script.contains("sed \"s/'/'\\\\\\\\''/g\""));
        assert!(term_script.contains("for _arg in \"$@\""));

        // 3. Bundle ownership checks reject symlinks on inner components, substring spoofing,
        //    and overwriting non-cowsh bundles.
        let foreign_bundle = root.join("Safari.app");
        let foreign_macos = foreign_bundle.join("Contents/MacOS");
        fs::create_dir_all(&foreign_macos).unwrap();
        fs::write(
            foreign_macos.join("launcher"),
            format!("#!/bin/sh\necho '{APP_LAUNCHER_MARKER}'\n"),
        )
        .unwrap();
        assert!(!is_cowsh_app_bundle(&foreign_bundle));

        let mut hijack = chrom.clone();
        hijack.slug = "safari".to_owned();
        hijack.bundle_path = foreign_bundle.clone();
        assert!(install_app(&store, hijack, Path::new("/usr/local/bin/cowsh")).is_err());

        // Symlinked Contents directory must fail is_cowsh_app_bundle.
        let real_contents = root.join("real-contents");
        fs::create_dir_all(real_contents.join("MacOS")).unwrap();
        fs::write(
            real_contents.join("MacOS/launcher"),
            format!("{APP_LAUNCHER_HEADER}echo ok\n"),
        )
        .unwrap();
        let sym_inner = root.join("SymInner.app");
        fs::create_dir_all(&sym_inner).unwrap();
        std::os::unix::fs::symlink(&real_contents, sym_inner.join("Contents")).unwrap();
        assert!(!is_cowsh_app_bundle(&sym_inner));

        // 4. Icon extraction guards, strict base64, and PNG IHDR validation.
        assert_eq!(build_icon_extract_command("../secret"), ":");
        assert_eq!(build_icon_extract_command("-rf"), ":");
        assert_eq!(build_icon_extract_command("foo*bar"), ":");
        let icon_cmd = build_icon_extract_command("org.test.App");
        assert!(icon_cmd.contains("mktemp -d /tmp/.cowsh-icon.XXXXXX"));
        assert!(icon_cmd.contains("-limit memory 128MiB -limit map 256MiB -limit time 10"));
        assert!(icon_cmd.contains("-- \"$FOUND\""));
        assert!(decode_base64("AA==AAAA").is_none()); // mid-stream padding rejected
        assert!(decode_base64("AB==").is_none()); // non-zero trailing pad bits rejected

        let mut bad_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        bad_png.extend_from_slice(&5000u32.to_be_bytes());
        bad_png.extend_from_slice(&16u32.to_be_bytes());
        bad_png.resize(33, 0);
        assert!(!validate_png_ihdr(&bad_png));

        // 5. XML 1.0 illegal control chars stripped; bundle name capped; reset_app_state keeps launch.log.
        assert_eq!(xml_escape("a\x00\x08b&c"), "ab&amp;c");
        assert!(sanitize_bundle_name(&"x".repeat(300)).len() <= MAX_BUNDLE_NAME_BYTES);

        let log_path = app_log_path(&store, "chrom-env").unwrap();
        let home_dir = app_state_home(&store, "chrom-env").unwrap();
        fs::create_dir_all(&home_dir).unwrap();
        fs::write(&log_path, "keep-me\n").unwrap();
        assert!(reset_app_state(&store, "chrom-env").unwrap());
        assert!(!home_dir.exists());
        assert!(log_path.is_file());

        // 6. XDG precedence: earlier entry in scan output wins; spoofed begin inside body ignored.
        let scan = format!(
            "{DESKTOP_SCAN_BEGIN}demo.desktop\n[Desktop Entry]\nType=Application\nName=UserDemo\nExec=user-demo\n{DESKTOP_SCAN_BEGIN}evil.desktop\n{DESKTOP_SCAN_END}\n\
             {DESKTOP_SCAN_BEGIN}demo.desktop\n[Desktop Entry]\nType=Application\nName=SysDemo\nExec=sys-demo\n{DESKTOP_SCAN_END}\n"
        );
        let parsed = parse_desktop_scan_output(&scan);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "UserDemo");
        assert!(
            build_desktop_scan_command().starts_with("for d in /root/.local/share/applications")
        );

        let _ = fs::remove_dir_all(&root);
    }
}
