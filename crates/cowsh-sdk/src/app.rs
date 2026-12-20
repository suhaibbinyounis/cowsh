//! Native macOS `.app` launchers (`cowsh app`).
//!
//! `cowsh app sync` inspects FreeDesktop `.desktop` entries inside a frozen Linux snapshot
//! and generates Spotlight-indexable macOS `.app` bundles under `~/Applications/cowsh Apps/`.
//! GUI apps launch with `cowsh --gui`, which uses cowsh's built-in Wayland-to-macOS window host.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::shim::rewrite_host_arg;
use crate::store::Store;
use crate::{HostMount, shell_single_quote};

/// Default guest mount point for `$HOME` when launching a desktop app.
pub const DEFAULT_APP_GUEST_HOME: &str = "/host-home";
/// Guest mount point for per-app persistent state when `$HOME` is not mounted or
/// `$COWSH_HOME` lives outside `$HOME`.
pub const DEFAULT_APP_STATE_GUEST_HOME: &str = "/app-home";
/// Marker line embedded in generated `.app/Contents/MacOS/launcher` scripts for safe removal.
pub const APP_LAUNCHER_MARKER: &str = "# cowsh-app v1";
/// Sentinel emitted between `.desktop` files during guest scan.
const DESKTOP_SCAN_BEGIN: &str = "___COWSH_DESKTOP_BEGIN___";
const DESKTOP_SCAN_END: &str = "___COWSH_DESKTOP_END___";
const ICON_B64_BEGIN: &str = "___COWSH_ICON_B64_BEGIN___";
const ICON_B64_END: &str = "___COWSH_ICON_B64_END___";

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

/// Clears a registered app's persistent state directory (`$COWSH_HOME/apps/<slug>`).
/// Returns `true` if saved state existed and was removed.
pub fn reset_app_state(store: &Store, slug: &str) -> io::Result<bool> {
    validate_app_slug(slug)?;
    let dir = store.apps_dir().join(slug);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir)?;
    Ok(true)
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
    "for d in /usr/share/applications /usr/local/share/applications /root/.local/share/applications /var/lib/flatpak/exports/share/applications /root/.local/share/flatpak/exports/share/applications; do \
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

/// Builds a guest shell command that locates the highest-resolution PNG or SVG icon
/// for `icon` (either an absolute path or a FreeDesktop icon theme name), rasterizes
/// SVG/XPM icons to 512x512 PNG when a guest converter is available, and prints the
/// PNG payload as base64 between `ICON_B64_BEGIN` and `ICON_B64_END` (capped at 2 MiB).
pub fn build_icon_extract_command(icon: &str) -> String {
    let icon_q = shell_single_quote(icon.trim());
    format!(
        "ICON={icon_q}; STEM=\"${{ICON%.*}}\"; FOUND=''; KIND=''; \
         if [ -f \"$ICON\" ]; then \
           case \"$ICON\" in \
             *.png|*.PNG) FOUND=\"$ICON\"; KIND=png ;; \
             *.svg|*.SVG) FOUND=\"$ICON\"; KIND=svg ;; \
             *.xpm|*.XPM) FOUND=\"$ICON\"; KIND=xpm ;; \
           esac; \
         fi; \
         if [ -z \"$FOUND\" ]; then \
           for root in \
             /usr/share/icons/hicolor \
             /usr/local/share/icons/hicolor \
             /root/.local/share/icons/hicolor \
             /var/lib/flatpak/exports/share/icons/hicolor \
             /root/.local/share/flatpak/exports/share/icons/hicolor; do \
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
           for dir in /usr/share/pixmaps /usr/local/share/pixmaps /usr/share/icons; do \
             for cand in \"$dir/$ICON.png\" \"$dir/$STEM.png\" \"$dir/$ICON\"; do \
               if [ -f \"$cand\" ]; then \
                 case \"$cand\" in *.png|*.PNG) FOUND=\"$cand\"; KIND=png; break 2 ;; esac; \
               fi; \
             done; \
           done; \
         fi; \
         if [ -z \"$FOUND\" ]; then \
           for root in \
             /usr/share/icons/hicolor \
             /usr/local/share/icons/hicolor \
             /root/.local/share/icons/hicolor \
             /var/lib/flatpak/exports/share/icons/hicolor \
             /root/.local/share/flatpak/exports/share/icons/hicolor; do \
             for cand in \"$root/scalable/apps/$ICON.svg\" \"$root/scalable/apps/$STEM.svg\" \"$root/scalable/apps/$ICON\"; do \
               if [ -f \"$cand\" ]; then \
                 case \"$cand\" in *.svg|*.SVG) FOUND=\"$cand\"; KIND=svg; break 2 ;; esac; \
               fi; \
             done; \
           done; \
         fi; \
         if [ -z \"$FOUND\" ]; then \
           for dir in /usr/share/pixmaps /usr/local/share/pixmaps; do \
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
           FOUND=$(find /usr/share/icons /usr/local/share/icons /usr/share/pixmaps /var/lib/flatpak/exports/share/icons /root/.local/share/icons \\( -type f -o -type l \\) \\( -iname \"$STEM.png\" -o -iname \"$ICON.png\" \\) 2>/dev/null | head -n 1); \
           if [ -n \"$FOUND\" ]; then KIND=png; else \
             FOUND=$(find /usr/share/icons /usr/local/share/icons /usr/share/pixmaps /var/lib/flatpak/exports/share/icons /root/.local/share/icons \\( -type f -o -type l \\) \\( -iname \"$STEM.svg\" -o -iname \"$ICON.svg\" \\) 2>/dev/null | head -n 1); \
             if [ -n \"$FOUND\" ]; then KIND=svg; fi; \
           fi; \
         fi; \
         OUT_PNG=''; TMP_PNG=''; \
         if [ \"$KIND\" = png ] && [ -f \"$FOUND\" ]; then \
           OUT_PNG=\"$FOUND\"; \
         elif [ \"$KIND\" = svg ] && [ -f \"$FOUND\" ]; then \
           TMP_PNG=\"/tmp/.cowsh-icon-$$.png\"; \
           if command -v rsvg-convert >/dev/null 2>&1; then \
             rsvg-convert -w 512 -h 512 \"$FOUND\" -o \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
           elif command -v magick >/dev/null 2>&1; then \
             magick -background none \"$FOUND\" -resize 512x512 \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
           elif command -v convert >/dev/null 2>&1; then \
             convert -background none \"$FOUND\" -resize 512x512 \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
           elif command -v python3 >/dev/null 2>&1; then \
             python3 -c 'import sys; import gi; gi.require_version(\"GdkPixbuf\",\"2.0\"); from gi.repository import GdkPixbuf; pb=GdkPixbuf.Pixbuf.new_from_file_at_scale(sys.argv[1],512,512,True); pb.savev(sys.argv[2],\"png\",[],[])' \"$FOUND\" \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
           fi; \
         elif [ \"$KIND\" = xpm ] && [ -f \"$FOUND\" ]; then \
           TMP_PNG=\"/tmp/.cowsh-icon-$$.png\"; \
           if command -v magick >/dev/null 2>&1; then \
             magick \"$FOUND\" -resize 512x512 \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
           elif command -v convert >/dev/null 2>&1; then \
             convert \"$FOUND\" -resize 512x512 \"$TMP_PNG\" 2>/dev/null && OUT_PNG=\"$TMP_PNG\"; \
           fi; \
         fi; \
         if [ -n \"$OUT_PNG\" ] && [ -f \"$OUT_PNG\" ]; then \
           SZ=$(wc -c < \"$OUT_PNG\" 2>/dev/null || echo 9999999); \
           if [ \"$SZ\" -le 2097152 ] && command -v base64 >/dev/null 2>&1; then \
             printf '{ICON_B64_BEGIN}\\n'; \
             base64 \"$OUT_PNG\"; \
             printf '\\n{ICON_B64_END}\\n'; \
           fi; \
         fi; \
         if [ -n \"$TMP_PNG\" ]; then rm -f \"$TMP_PNG\"; fi"
    )
}

/// Decodes a PNG payload emitted by `build_icon_extract_command`.
pub fn parse_icon_extract_output(stdout: &str) -> Option<Vec<u8>> {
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
                // Verify PNG magic header.
                if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
                    return Some(bytes);
                }
            }
            return None;
        } else if collecting {
            b64.push_str(trimmed);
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
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

/// Converts a PNG image into `Contents/Resources/AppIcon.icns` inside `bundle_path`
/// using macOS's built-in `sips` and `iconutil` tools. Returns `Ok(true)` if created.
pub fn install_app_icon_png(bundle_path: &Path, png_bytes: &[u8]) -> io::Result<bool> {
    if png_bytes.len() < 8 || &png_bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Ok(false);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work_dir = std::env::temp_dir().join(format!("cowsh-icon-{}-{nanos}", std::process::id()));
    let iconset_dir = work_dir.join("AppIcon.iconset");
    fs::create_dir_all(&iconset_dir)?;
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
        let resources_dir = bundle_path.join("Contents").join("Resources");
        fs::create_dir_all(&resources_dir)?;
        let icns_path = resources_dir.join("AppIcon.icns");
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

    let _ = fs::remove_dir_all(&work_dir);
    Ok(created)
}

/// Resolves the host macOS IANA timezone name (for example `Asia/Kolkata`) from `/etc/localtime`.
pub fn host_iana_timezone() -> Option<String> {
    let target = fs::read_link("/etc/localtime").ok()?;
    let target_str = target.to_string_lossy();
    let (_, tz) = target_str.split_once("zoneinfo/")?;
    let tz = tz.trim().trim_start_matches('/');
    if tz.is_empty()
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

fn render_launcher_script(spec: &AppSpec, cowsh_bin: &Path) -> String {
    let bin_quoted = shell_single_quote(&cowsh_bin.display().to_string());
    let slug_quoted = shell_single_quote(&spec.slug);
    let header = format!(
        "#!/bin/sh\n\
         {APP_LAUNCHER_MARKER}\n\
         # App: {} (snapshot: {})\n\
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
             if [ ! -t 2 ]; then\n\
               LOG_DIR=\"${{COWSH_HOME:-$HOME/.cowsh}}/apps/{slug}\"\n\
               mkdir -p \"$LOG_DIR\" 2>/dev/null || true\n\
               exec >>\"$LOG_DIR/launch.log\" 2>&1\n\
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
    if !spec.guest_home.starts_with('/') || spec.guest_home.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("guest home path `{}` must be absolute", spec.guest_home),
        ));
    }

    let contents_dir = spec.bundle_path.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    fs::create_dir_all(&macos_dir)?;

    let mut has_icon = contents_dir
        .join("Resources")
        .join("AppIcon.icns")
        .is_file();
    if let Some(png) = icon_png
        && let Ok(true) = install_app_icon_png(&spec.bundle_path, png)
    {
        has_icon = true;
    }

    let plist_path = contents_dir.join("Info.plist");
    fs::write(&plist_path, render_info_plist(&spec, has_icon))?;

    let launcher_path = macos_dir.join("launcher");
    let tmp = macos_dir.join(format!(".launcher.tmp.{}", std::process::id()));
    fs::write(&tmp, render_launcher_script(&spec, cowsh_bin))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, &launcher_path)?;

    if has_icon {
        let _ = Command::new("/usr/bin/touch")
            .arg(&spec.bundle_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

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

/// Builds the complete launch plan (guest shell command + VirtIO-fs mount) for `spec`,
/// automatically configuring Wayland env vars, host timezone, and per-app persistent
/// `$HOME` when `spec.persist` is enabled.
pub fn build_app_launch_plan(
    store: &Store,
    spec: &AppSpec,
    host_home: Option<&Path>,
    raw_args: &[String],
) -> io::Result<AppLaunchPlan> {
    let mut mount: Option<HostMount> = None;
    let mut guest_app_home: Option<String> = None;

    if spec.persist {
        let state_home = app_state_home(store, &spec.slug)?;
        fs::create_dir_all(&state_home)?;
        let mapped_inside_host_home = if spec.mount_home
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
        } else {
            guest_app_home = Some(DEFAULT_APP_STATE_GUEST_HOME.to_owned());
            mount = Some(HostMount::new(state_home, DEFAULT_APP_STATE_GUEST_HOME));
        }
    } else if spec.mount_home
        && let Some(hh) = host_home
    {
        mount = Some(HostMount::new(hh.to_path_buf(), spec.guest_home.clone()));
    }

    let mut setup_parts = vec!["export PATH=\"$PATH:/usr/local/games:/usr/games\"".to_owned()];
    if spec.gui {
        setup_parts.push(
            "export MOZ_ENABLE_WAYLAND=1 GDK_BACKEND=wayland QT_QPA_PLATFORM=wayland ELECTRON_OZONE_PLATFORM_HINT=wayland SDL_VIDEODRIVER=wayland XDG_SESSION_TYPE=wayland LIBGL_ALWAYS_SOFTWARE=1".to_owned(),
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

    let exec_cmd = build_app_guest_command(
        spec,
        if spec.mount_home { host_home } else { None },
        raw_args,
    );
    let command = if setup_parts.is_empty() {
        exec_cmd
    } else {
        format!("{}; exec {exec_cmd}", setup_parts.join("; "))
    };

    Ok(AppLaunchPlan { command, mount })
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
        assert!(plan.command.contains("exec firefox --no-remote"));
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
}
