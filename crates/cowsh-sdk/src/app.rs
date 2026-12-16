//! Native macOS `.app` launchers (`cowsh app`) and X11 GUI display bridging (`--gui`).
//!
//! `cowsh app sync` inspects FreeDesktop `.desktop` entries inside a frozen Linux snapshot
//! and generates Spotlight-indexable macOS `.app` bundles under `~/Applications/cowsh Apps/`.
//! For GUI apps, `GuiBridge` binds an ephemeral local TCP port (`127.0.0.1:6000 + D`) and
//! bidirectionally proxies guest X11 connections (`DISPLAY=10.0.2.2:<D>`) to the host
//! macOS XQuartz Unix domain socket (or TCP display), without requiring `nolisten_tcp = 0`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::shell_single_quote;
use crate::shim::rewrite_host_arg;
use crate::store::Store;

/// Default guest mount point for `$HOME` when launching a desktop app.
pub const DEFAULT_APP_GUEST_HOME: &str = "/host-home";
/// Marker line embedded in generated `.app/Contents/MacOS/launcher` scripts for safe removal.
pub const APP_LAUNCHER_MARKER: &str = "# cowsh-app v1";
/// Sentinel emitted between `.desktop` files during guest scan.
const DESKTOP_SCAN_BEGIN: &str = "___COWSH_DESKTOP_BEGIN___";
const DESKTOP_SCAN_END: &str = "___COWSH_DESKTOP_END___";

/// Host X11 server target on macOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum X11Target {
    /// Unix domain socket (e.g. macOS launchd XQuartz socket or `/tmp/.X11-unix/X0`).
    Unix(PathBuf),
    /// TCP display endpoint `(host, port)`.
    Tcp(String, u16),
}

impl X11Target {
    /// Human-readable description of the host X11 target.
    pub fn display_label(&self) -> String {
        match self {
            X11Target::Unix(path) => path.display().to_string(),
            X11Target::Tcp(host, port) => format!("{host}:{port}"),
        }
    }
}

/// Parses a `DISPLAY` string into an `X11Target`.
pub fn parse_x11_display(raw: &str) -> Option<X11Target> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // macOS launchd XQuartz socket paths start with '/' (e.g. /private/tmp/com.apple.launchd.../org.xquartz:0)
    if trimmed.starts_with('/') {
        return Some(X11Target::Unix(PathBuf::from(trimmed)));
    }
    // Standard X11 DISPLAY syntax: [host]:display[.screen]
    let (host, rest) = trimmed.split_once(':')?;
    let disp_str = rest.split('.').next()?;
    let disp_num: u16 = disp_str.parse().ok()?;
    let port = 6000u16.checked_add(disp_num)?;
    if host.is_empty() || host == "unix" {
        let sock = PathBuf::from(format!("/tmp/.X11-unix/X{disp_num}"));
        if sock.exists() || host == "unix" {
            return Some(X11Target::Unix(sock));
        }
        return Some(X11Target::Tcp("127.0.0.1".to_owned(), port));
    }
    Some(X11Target::Tcp(host.to_owned(), port))
}

/// Resolves the active macOS X11 display target from `$DISPLAY` or `/tmp/.X11-unix/X0`.
pub fn resolve_host_x11_target() -> io::Result<X11Target> {
    if let Ok(display) = std::env::var("DISPLAY")
        && let Some(target) = parse_x11_display(&display)
    {
        return Ok(target);
    }
    let fallback = PathBuf::from("/tmp/.X11-unix/X0");
    if fallback.exists() {
        return Ok(X11Target::Unix(fallback));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no host X11 display found (DISPLAY is unset and /tmp/.X11-unix/X0 does not exist). \
         Install XQuartz (`brew install --cask xquartz`), start it (or log out/in for launchd activation), and retry.",
    ))
}

/// In-process TCP-to-X11 proxy allowing a Linux guest (`DISPLAY=10.0.2.2:<D>`) to render
/// windows on macOS XQuartz over cowsh's `10.0.2.2` host gateway without opening TCP on XQuartz.
pub struct GuiBridge {
    display_num: u16,
    port: u16,
    target: X11Target,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl GuiBridge {
    /// Starts a new X11 TCP-to-target bridge on `127.0.0.1:(6000 + D)` (`D` in `10..=99`).
    pub fn start(target: X11Target) -> io::Result<Self> {
        let mut bound: Option<(u16, u16, TcpListener)> = None;
        for d in 10u16..=99u16 {
            let port = 6000 + d;
            if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
                bound = Some((d, port, listener));
                break;
            }
        }
        let (display_num, port, listener) = bound.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                "could not bind any local X11 bridge port in 127.0.0.1:6010..=6099",
            )
        })?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let target_bg = target.clone();
        let handle = thread::Builder::new()
            .name(format!("cowsh-x11-bridge-{display_num}"))
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((client, _)) => {
                            let _ = client.set_nonblocking(false);
                            let t = target_bg.clone();
                            let _ = thread::Builder::new().name("cowsh-x11-conn".into()).spawn(
                                move || {
                                    let _ = proxy_x11_connection(client, &t);
                                },
                            );
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            display_num,
            port,
            target,
            stop,
            handle: Some(handle),
        })
    }

    /// Guest `DISPLAY` environment value (`10.0.2.2:<display_num>`).
    pub fn guest_display(&self) -> String {
        format!("10.0.2.2:{}", self.display_num)
    }

    /// Host loopback port (`6000 + display_num`).
    pub fn host_port(&self) -> u16 {
        self.port
    }

    /// Display number `D` where `port == 6000 + D`.
    pub fn display_num(&self) -> u16 {
        self.display_num
    }

    /// Underlying host X11 target.
    pub fn target(&self) -> &X11Target {
        &self.target
    }
}

impl Drop for GuiBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn proxy_x11_connection(client: TcpStream, target: &X11Target) -> io::Result<()> {
    let _ = client.set_nodelay(true);
    match target {
        X11Target::Unix(path) => {
            let upstream = UnixStream::connect(path)?;
            let mut c_rd = client.try_clone()?;
            let mut c_wr = client;
            let mut u_rd = upstream.try_clone()?;
            let mut u_wr = upstream;
            let t1 = thread::spawn(move || {
                let _ = copy_stream(&mut c_rd, &mut u_wr);
                let _ = u_wr.shutdown(std::net::Shutdown::Write);
            });
            let _ = copy_stream(&mut u_rd, &mut c_wr);
            let _ = c_wr.shutdown(std::net::Shutdown::Write);
            let _ = t1.join();
            Ok(())
        }
        X11Target::Tcp(host, port) => {
            let upstream = TcpStream::connect((host.as_str(), *port))?;
            let _ = upstream.set_nodelay(true);
            let mut c_rd = client.try_clone()?;
            let mut c_wr = client;
            let mut u_rd = upstream.try_clone()?;
            let mut u_wr = upstream;
            let t1 = thread::spawn(move || {
                let _ = copy_stream(&mut c_rd, &mut u_wr);
                let _ = u_wr.shutdown(std::net::Shutdown::Write);
            });
            let _ = copy_stream(&mut u_rd, &mut c_wr);
            let _ = c_wr.shutdown(std::net::Shutdown::Write);
            let _ = t1.join();
            Ok(())
        }
    }
}

fn copy_stream(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<()> {
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        writer.write_all(&buf[..n])?;
    }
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
    pub terminal: bool,
    #[serde(default = "default_true")]
    pub gui: bool,
    #[serde(default = "default_true")]
    pub net: bool,
    #[serde(default = "default_true")]
    pub mount_home: bool,
    #[serde(default = "default_guest_home")]
    pub guest_home: String,
    pub bundle_path: PathBuf,
    #[serde(default)]
    pub desktop_id: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_guest_home() -> String {
    DEFAULT_APP_GUEST_HOME.to_owned()
}

/// Default macOS Applications directory for Spotlight-indexed cowsh launchers.
pub fn default_apps_bundle_dir() -> io::Result<PathBuf> {
    if let Ok(override_dir) = std::env::var("COWSH_APPS_DIR")
        && !override_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(override_dir));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "HOME is not set; pass --dir or set COWSH_APPS_DIR",
        )
    })?;
    Ok(PathBuf::from(home).join("Applications").join("cowsh Apps"))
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
    if trimmed.is_empty() {
        "Linux App".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Strips FreeDesktop `Exec=` field codes (`%f`, `%F`, `%u`, `%U`, `%i`, `%c`, `%k`, etc.)
/// and unescapes `%%` -> `%`.
pub fn clean_desktop_exec(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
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
    // Collapse redundant whitespace while keeping arguments intact.
    let mut collapsed = String::with_capacity(out.len());
    let mut in_space = false;
    for ch in out.trim().chars() {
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

/// Parses a single FreeDesktop `.desktop` file into a `DesktopEntry`.
/// Returns `None` for non-`Application` entries, `NoDisplay=true`, `Hidden=true`, or missing `Name`/`Exec`.
pub fn parse_desktop_entry(filename: &str, content: &str) -> Option<DesktopEntry> {
    let mut in_section = false;
    let mut entry_type: Option<String> = None;
    let mut name: Option<String> = None;
    let mut comment: Option<String> = None;
    let mut exec: Option<String> = None;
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
        icon,
        terminal,
        categories,
    })
}

/// POSIX shell command run inside a snapshot to dump all `.desktop` files in one pass.
pub fn build_desktop_scan_command() -> &'static str {
    "for d in /usr/share/applications /usr/local/share/applications /root/.local/share/applications; do \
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
pub fn parse_desktop_scan_output(stdout: &str) -> Vec<DesktopEntry> {
    let mut by_slug: BTreeMap<String, DesktopEntry> = BTreeMap::new();
    let mut current_name: Option<String> = None;
    let mut buf = String::new();

    for line in stdout.lines() {
        if let Some(name) = line.strip_prefix(DESKTOP_SCAN_BEGIN) {
            current_name = Some(name.trim().to_owned());
            buf.clear();
        } else if line.trim() == DESKTOP_SCAN_END {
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

fn save_registry(store: &Store, map: &BTreeMap<String, AppSpec>) -> io::Result<()> {
    let dir = store.apps_dir();
    fs::create_dir_all(&dir)?;
    let path = registry_path(store);
    let tmp = dir.join(format!(".apps.json.tmp.{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(map)
        .map_err(|e| io::Error::other(format!("serialize apps registry: {e}")))?;
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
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

fn render_info_plist(spec: &AppSpec) -> String {
    let bundle_id = format!("in.suhaib.cowsh.app.{}", spec.slug);
    let name_xml = xml_escape(&spec.name);
    let id_xml = xml_escape(&bundle_id);
    let version = env!("CARGO_PKG_VERSION");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>launcher</string>
    <key>CFBundleIdentifier</key>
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

fn render_launcher_script(spec: &AppSpec, cowsh_bin: &Path) -> String {
    let bin_quoted = shell_single_quote(&cowsh_bin.display().to_string());
    let slug_quoted = shell_single_quote(&spec.slug);
    let header = format!(
        "#!/bin/sh\n\
         {APP_LAUNCHER_MARKER}\n\
         # App: {} (snapshot: {})\n\
         if [ -z \"${{COWSH_BIN:-}}\" ]; then\n\
           COWSH_BIN={bin_quoted}\n\
         fi\n\
         if [ ! -x \"$COWSH_BIN\" ]; then\n\
           COWSH_BIN=\"$(command -v cowsh 2>/dev/null || echo cowsh)\"\n\
         fi\n",
        spec.name, spec.snapshot
    );
    if spec.terminal {
        format!(
            "{header}\
             if [ -t 0 ] && [ -t 1 ]; then\n\
               exec \"$COWSH_BIN\" app launch {slug_quoted} -- \"$@\"\n\
             fi\n\
             exec /usr/bin/osascript -e 'on run argv' \\\n\
               -e 'set cmd to item 1 of argv' \\\n\
               -e 'tell application \"Terminal\"' \\\n\
               -e '  activate' \\\n\
               -e '  do script cmd' \\\n\
               -e 'end tell' \\\n\
               -e 'end run' \"'$COWSH_BIN' app launch {slug_quoted}\"\n"
        )
    } else {
        format!(
            "{header}\
             exec \"$COWSH_BIN\" app launch {slug_quoted} -- \"$@\"\n"
        )
    }
}

/// Writes the native macOS `.app` bundle on disk and registers `spec` in `$COWSH_HOME/apps/apps.json`.
pub fn install_app(store: &Store, spec: AppSpec, cowsh_bin: &Path) -> io::Result<AppSpec> {
    validate_app_slug(&spec.slug)?;
    if !spec.guest_home.starts_with('/') || spec.guest_home.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("guest home path `{}` must be absolute", spec.guest_home),
        ));
    }

    let contents_dir = spec.bundle_path.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    fs::create_dir_all(&macos_dir)?;

    let plist_path = contents_dir.join("Info.plist");
    fs::write(&plist_path, render_info_plist(&spec))?;

    let launcher_path = macos_dir.join("launcher");
    let tmp = macos_dir.join(format!(".launcher.tmp.{}", std::process::id()));
    fs::write(&tmp, render_launcher_script(&spec, cowsh_bin))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, &launcher_path)?;

    let mut reg = load_registry(store)?;
    reg.insert(spec.slug.clone(), spec.clone());
    save_registry(store, &reg)?;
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
    let launcher_path = bundle_path.join("Contents").join("MacOS").join("launcher");
    fs::read_to_string(&launcher_path)
        .map(|content| content.contains(APP_LAUNCHER_MARKER))
        .unwrap_or(false)
}

/// Discovers all `cowsh`-managed `.app` bundles belonging to `store` (and, when
/// `include_default_dir` is true, any orphaned marked `.app` bundles under
/// `default_apps_bundle_dir()`).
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

    if include_default_dir
        && let Ok(default_dir) = default_apps_bundle_dir()
        && let Ok(entries) = fs::read_dir(&default_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("app")
                && is_cowsh_app_bundle(&path)
            {
                push_unique(path);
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

    if include_default_dir
        && let Ok(default_dir) = default_apps_bundle_dir()
        && !parent_dirs.contains(&default_dir)
    {
        parent_dirs.push(default_dir);
    }
    for dir in parent_dirs {
        remove_empty_cowsh_apps_dir(&dir);
    }

    let reg_file = registry_path(store);
    if reg_file.exists() {
        let _ = fs::remove_file(reg_file);
    }

    Ok(removed)
}

/// Removes a registered app and safely deletes its `.app` bundle if it carries `APP_LAUNCHER_MARKER`.
pub fn remove_app(store: &Store, slug: &str) -> io::Result<bool> {
    validate_app_slug(slug)?;
    let mut reg = load_registry(store)?;
    let Some(spec) = reg.remove(slug) else {
        return Ok(false);
    };
    if is_cowsh_app_bundle(&spec.bundle_path) {
        let _ = fs::remove_dir_all(&spec.bundle_path);
        if let Some(parent) = spec.bundle_path.parent() {
            remove_empty_cowsh_apps_dir(parent);
        }
    }
    save_registry(store, &reg)?;
    Ok(true)
}

/// Lists all registered macOS `.app` launchers sorted by slug.
pub fn list_apps(store: &Store) -> io::Result<Vec<AppSpec>> {
    Ok(load_registry(store)?.into_values().collect())
}

/// Loads a single registered app by slug.
pub fn get_app(store: &Store, slug: &str) -> io::Result<Option<AppSpec>> {
    validate_app_slug(slug)?;
    Ok(load_registry(store)?.remove(slug))
}

/// Builds the guest shell command to execute `spec` with optional host file arguments rewritten
/// into `spec.guest_home`.
pub fn build_app_guest_command(
    spec: &AppSpec,
    host_home: Option<&Path>,
    raw_args: &[String],
) -> String {
    let mut cmd = spec.exec.clone();
    for arg in raw_args {
        let rewritten = if let Some(home) = host_home {
            rewrite_host_arg(arg, home, &spec.guest_home)
        } else {
            arg.clone()
        };
        cmd.push(' ');
        cmd.push_str(&shell_single_quote(&rewritten));
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};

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
    fn resolves_x11_display_formats() {
        assert_eq!(
            parse_x11_display("/private/tmp/com.apple.launchd.abc/org.xquartz:0"),
            Some(X11Target::Unix(PathBuf::from(
                "/private/tmp/com.apple.launchd.abc/org.xquartz:0"
            )))
        );
        assert_eq!(
            parse_x11_display("127.0.0.1:2.0"),
            Some(X11Target::Tcp("127.0.0.1".to_owned(), 6002))
        );
        assert_eq!(
            parse_x11_display("unix:0"),
            Some(X11Target::Unix(PathBuf::from("/tmp/.X11-unix/X0")))
        );
        assert_eq!(parse_x11_display(""), None);
        assert_eq!(parse_x11_display("bogus"), None);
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
            terminal: false,
            gui: true,
            net: true,
            mount_home: true,
            guest_home: DEFAULT_APP_GUEST_HOME.to_owned(),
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
    fn gui_bridge_relays_tcp_to_unix_socket() {
        let dir = temp_dir("x11-bridge");
        let sock_path = dir.join("X0");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).unwrap();
            stream.write_all(&buf[..n]).unwrap();
        });

        let bridge = GuiBridge::start(X11Target::Unix(sock_path.clone())).unwrap();
        assert!(bridge.guest_display().starts_with("10.0.2.2:"));
        assert_eq!(bridge.host_port(), 6000 + bridge.display_num());

        let mut client = TcpStream::connect(("127.0.0.1", bridge.host_port())).unwrap();
        client.write_all(b"x11-hello").unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).unwrap();
        assert_eq!(resp, b"x11-hello");

        server.join().unwrap();
        drop(bridge);
        let _ = fs::remove_dir_all(&dir);
    }
}
