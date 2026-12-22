use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::shell_single_quote;
use crate::store::{Store, validate_name};

pub const DEFAULT_SHIM_GUEST_DIR: &str = "/work";
const SHIM_SCRIPT_MARKER: &str = "# cowsh-shim v1";
const SHIM_SCRIPT_HEADER: &str = "#!/bin/sh\n# cowsh-shim v1\n";
const SHIM_REGISTRY_FILE: &str = "shims.json";
const SHIM_LOCK_FILE: &str = ".shims.lock";
const SHIM_HEADER_READ_LIMIT: u64 = 256;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_guest_dir() -> String {
    DEFAULT_SHIM_GUEST_DIR.to_owned()
}

/// Configuration for a host-side Linux command shim stored in `$COWSH_HOME/shims/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimSpec {
    pub command: String,
    #[serde(default)]
    pub snapshot: Option<String>,
    #[serde(default = "default_guest_dir")]
    pub guest_dir: String,
    #[serde(default)]
    pub net: bool,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ShimRegistry {
    version: u32,
    shims: BTreeMap<String, ShimSpec>,
}

impl Default for ShimRegistry {
    fn default() -> Self {
        Self {
            version: 1,
            shims: BTreeMap::new(),
        }
    }
}

struct ShimLock {
    file: File,
}

impl ShimLock {
    fn acquire(dir: &Path) -> io::Result<Self> {
        let lock_path = dir.join(SHIM_LOCK_FILE);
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

impl Drop for ShimLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode))?;
        }
        fs::rename(&tmp_path, dest)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn is_cowsh_shim_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return false;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut buf = Vec::new();
    if file
        .take(SHIM_HEADER_READ_LIMIT)
        .read_to_end(&mut buf)
        .is_err()
    {
        return false;
    }
    buf.starts_with(SHIM_SCRIPT_HEADER.as_bytes())
}

fn validate_shim_command(command: &str) -> io::Result<()> {
    let trimmed = command.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.chars().any(|c| c.is_control()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shim command must be non-empty, single-line, without control chars or leading '-'",
        ));
    }
    Ok(())
}

/// Validates a host shim executable name (single safe filename inside `$COWSH_HOME/shims/`).
pub fn validate_shim_alias(alias: &str) -> io::Result<()> {
    if alias.is_empty()
        || alias == "."
        || alias == ".."
        || alias.starts_with('.')
        || alias.starts_with('-')
        || alias.eq_ignore_ascii_case(SHIM_REGISTRY_FILE)
        || alias.eq_ignore_ascii_case(SHIM_LOCK_FILE)
        || alias.len() > 64
        || !alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "invalid shim alias `{alias}`; use 1..=64 ASCII letters, digits, `.`, `-`, `_`, or `+` (no leading `.` or `-`)"
            ),
        ));
    }
    Ok(())
}

/// Derives the default host alias from a guest command (using its basename if it contains `/`).
pub fn default_alias_for_command(command: &str) -> io::Result<String> {
    validate_shim_command(command)?;
    let trimmed = command.trim();
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    validate_shim_alias(base)?;
    Ok(base.to_owned())
}

fn registry_path(store: &Store) -> PathBuf {
    store.shims_dir().join(SHIM_REGISTRY_FILE)
}

fn load_registry(store: &Store) -> io::Result<ShimRegistry> {
    let path = registry_path(store);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ShimRegistry::default()),
        Err(e) => return Err(e),
    };
    serde_json::from_slice(&bytes).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid shim registry {}: {err}", path.display()),
        )
    })
}

fn save_registry_locked(store: &Store, reg: &ShimRegistry) -> io::Result<()> {
    let dir = store.shims_dir();
    let path = registry_path(store);
    let json = serde_json::to_vec_pretty(reg).map_err(io::Error::other)?;
    write_file_atomic_exclusive(&dir, SHIM_REGISTRY_FILE, &json, &path, 0o600)
}

/// Registers a shim in `$COWSH_HOME/shims/shims.json` and writes its executable wrapper script.
pub fn add_shim(
    store: &Store,
    alias: &str,
    spec: ShimSpec,
    cowsh_bin: &Path,
) -> io::Result<PathBuf> {
    validate_shim_alias(alias)?;
    validate_shim_command(&spec.command)?;
    if !spec.guest_dir.starts_with('/') || spec.guest_dir.chars().any(|c| c.is_control()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "shim guest directory `{}` must be an absolute Linux path",
                spec.guest_dir
            ),
        ));
    }
    if let Some(ref snap) = spec.snapshot {
        validate_name(snap)?;
    }

    let dir = store.shims_dir();
    fs::create_dir_all(&dir)?;
    let _lock = ShimLock::acquire(&dir)?;

    let mut reg = load_registry(store)?;
    if let Some(conflict) = reg
        .shims
        .keys()
        .find(|k| k.as_str() != alias && k.eq_ignore_ascii_case(alias))
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "shim alias `{alias}` collides with existing `{conflict}` on case-insensitive filesystems"
            ),
        ));
    }

    let shim_path = dir.join(alias);
    let existed_on_disk = match fs::symlink_metadata(&shim_path) {
        Ok(_) => {
            if !is_cowsh_shim_file(&shim_path) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to overwrite non-cowsh file at {}",
                        shim_path.display()
                    ),
                ));
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };

    let quoted_bin = shell_single_quote(&cowsh_bin.to_string_lossy());
    let quoted_alias = shell_single_quote(alias);
    let script = format!(
        "#!/bin/sh\n{SHIM_SCRIPT_MARKER}\nif [ -z \"${{COWSH_BIN:-}}\" ]; then\n    COWSH_BIN={quoted_bin}\nfi\nif [ ! -x \"$COWSH_BIN\" ]; then\n    COWSH_BIN=\"cowsh\"\nfi\nexec \"$COWSH_BIN\" shim exec {quoted_alias} -- \"$@\"\n"
    );
    // Write wrapper script BEFORE updating registry so registry never references a missing shim.
    write_file_atomic_exclusive(&dir, alias, script.as_bytes(), &shim_path, 0o755)?;

    let had_entry = reg.shims.contains_key(alias);
    reg.shims.insert(alias.to_owned(), spec);
    if let Err(err) = save_registry_locked(store, &reg) {
        if !had_entry && !existed_on_disk {
            let _ = fs::remove_file(&shim_path);
        }
        return Err(err);
    }
    Ok(shim_path)
}

/// Looks up a registered shim by alias.
pub fn get_shim(store: &Store, alias: &str) -> io::Result<Option<ShimSpec>> {
    validate_shim_alias(alias)?;
    let reg = load_registry(store)?;
    Ok(reg.shims.get(alias).cloned())
}

/// Returns all registered shims sorted by alias.
pub fn list_shims(store: &Store) -> io::Result<Vec<(String, ShimSpec)>> {
    let reg = load_registry(store)?;
    Ok(reg.shims.into_iter().collect())
}

/// Removes a shim from `$COWSH_HOME/shims/shims.json` and deletes its wrapper script.
pub fn remove_shim(store: &Store, alias: &str) -> io::Result<bool> {
    validate_shim_alias(alias)?;
    let dir = store.shims_dir();
    if !dir.is_dir() {
        return Ok(false);
    }
    let _lock = ShimLock::acquire(&dir)?;
    let shim_path = dir.join(alias);
    let mut removed_file = false;
    match fs::symlink_metadata(&shim_path) {
        Ok(_) => {
            if !is_cowsh_shim_file(&shim_path) {
                eprintln!(
                    "Warning: refusing to remove non-cowsh file at {}; preserving registry entry for `{alias}`",
                    shim_path.display()
                );
                return Ok(false);
            }
            fs::remove_file(&shim_path)?;
            removed_file = true;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let mut reg = load_registry(store)?;
    let existed = reg.shims.remove(alias).is_some();
    if existed {
        save_registry_locked(store, &reg)?;
    }
    Ok(existed || removed_file)
}

fn path_strip_prefix(value: &str, prefix: &str) -> Option<String> {
    if cfg!(target_os = "macos") {
        let vp = Path::new(value);
        let pp = Path::new(prefix);
        let mut v_comps = vp.components();
        for pc in pp.components() {
            let vc = v_comps.next()?;
            if !vc
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&pc.as_os_str().to_string_lossy())
            {
                return None;
            }
        }
        let rem = v_comps.as_path();
        if rem.as_os_str().is_empty() {
            Some(String::new())
        } else {
            Some(rem.to_string_lossy().into_owned())
        }
    } else if value == prefix {
        Some(String::new())
    } else {
        value
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(ToOwned::to_owned)
    }
}

fn rewrite_single_path(value: &str, host_prefixes: &[String], guest_dir: &str) -> Option<String> {
    let guest_trimmed = guest_dir.trim_end_matches('/');
    let guest_base = if guest_trimmed.is_empty() {
        "/"
    } else {
        guest_trimmed
    };
    for prefix in host_prefixes {
        if let Some(rel) = path_strip_prefix(value, prefix) {
            if rel.is_empty() {
                return Some(guest_base.to_owned());
            }
            if guest_base == "/" {
                return Some(format!("/{rel}"));
            }
            return Some(format!("{guest_base}/{rel}"));
        }
    }
    None
}

fn canonicalize_longest_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = path;
    let mut tail = Vec::new();
    let base = loop {
        match fs::canonicalize(cur) {
            Ok(canon) => break canon,
            Err(_) => {
                let comp = cur.components().next_back()?;
                match comp {
                    Component::RootDir | Component::Prefix(_) => return None,
                    _ => tail.push(comp.as_os_str().to_os_string()),
                }
                cur = cur.parent()?;
            }
        }
    };
    let mut resolved = base;
    for part in tail.into_iter().rev() {
        if part == "." {
            continue;
        } else if part == ".." {
            resolved.pop();
        } else {
            resolved.push(part);
        }
    }
    Some(resolved)
}

/// Rewrites absolute host paths inside `host_cwd` (including `--flag=/host/path`)
/// into the corresponding guest mount path so IDE and build-tool arguments work seamlessly.
pub fn rewrite_host_arg(arg: &str, host_cwd: &Path, guest_dir: &str) -> String {
    let mut prefixes = Vec::new();
    let mut push_prefix = |p: String| {
        if !p.is_empty() && !prefixes.contains(&p) {
            prefixes.push(p);
        }
    };
    let raw = host_cwd.to_string_lossy().trim_end_matches('/').to_owned();
    push_prefix(raw);
    if let Ok(canon) = fs::canonicalize(host_cwd) {
        let c = canon.to_string_lossy().trim_end_matches('/').to_owned();
        if let Some(stripped) = c.strip_prefix("/private")
            && (stripped == "/var"
                || stripped.starts_with("/var/")
                || stripped == "/tmp"
                || stripped.starts_with("/tmp/"))
        {
            push_prefix(stripped.to_owned());
        }
        push_prefix(c);
    }
    if let Some(rewritten) = rewrite_host_value(arg, &prefixes, guest_dir) {
        return rewritten;
    }
    if let Some((flag, val)) = arg.split_once('=')
        && let Some(rewritten) = rewrite_host_value(val, &prefixes, guest_dir)
    {
        return format!("{flag}={rewritten}");
    }
    arg.to_owned()
}

fn rewrite_host_value(value: &str, prefixes: &[String], guest_dir: &str) -> Option<String> {
    if !value.starts_with('/') {
        return None;
    }
    let path = Path::new(value);
    if let Some(canon) = canonicalize_longest_ancestor(path) {
        let canon_str = canon.to_string_lossy();
        if let Some(rewritten) = rewrite_single_path(&canon_str, prefixes, guest_dir) {
            return Some(rewritten);
        }
    }
    if let Some(rewritten) = rewrite_single_path(value, prefixes, guest_dir) {
        // Avoid rewriting paths containing `..` traversal when no ancestor canonicalized.
        if !path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Some(rewritten);
        }
    }
    None
}

/// Builds the guest shell invocation (`cd <guest_dir> && exec <command> <args...>`) for a shim.
pub fn build_shim_guest_command(spec: &ShimSpec, args: &[String], host_cwd: &Path) -> String {
    let mut out = format!(
        "cd {} && exec {}",
        shell_single_quote(&spec.guest_dir),
        shell_single_quote(&spec.command)
    );
    for arg in args {
        let rewritten = rewrite_host_arg(arg, host_cwd, &spec.guest_dir);
        out.push(' ');
        out.push_str(&shell_single_quote(&rewritten));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_store(label: &str) -> (PathBuf, Store) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cowsh-shim-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let store = Store::with_root(&root);
        (root, store)
    }

    #[test]
    fn shim_add_list_get_and_remove_roundtrip() {
        let (root, store) = temp_store("roundtrip");
        let spec = ShimSpec {
            command: "/usr/bin/gcc".into(),
            snapshot: Some("debian".into()),
            guest_dir: "/work".into(),
            net: false,
            read_only: false,
        };
        let alias = default_alias_for_command(&spec.command).unwrap();
        assert_eq!(alias, "gcc");

        let shim_path =
            add_shim(&store, &alias, spec.clone(), Path::new("/opt/bin/cowsh")).expect("add_shim");
        assert!(shim_path.is_file());
        let body = fs::read_to_string(&shim_path).unwrap();
        assert!(body.contains(SHIM_SCRIPT_MARKER));
        assert!(body.contains("shim exec 'gcc' -- \"$@\""));

        assert_eq!(get_shim(&store, "gcc").unwrap(), Some(spec.clone()));
        assert_eq!(list_shims(&store).unwrap(), vec![("gcc".into(), spec)]);

        assert!(remove_shim(&store, "gcc").unwrap());
        assert!(!shim_path.exists());
        assert_eq!(get_shim(&store, "gcc").unwrap(), None);
        assert!(!remove_shim(&store, "gcc").unwrap());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shim_rejects_invalid_alias_and_preserves_foreign_files() {
        let (root, store) = temp_store("safety");
        assert!(validate_shim_alias("../escape").is_err());
        assert!(validate_shim_alias("bad name").is_err());
        assert!(validate_shim_alias("shims.json").is_err());

        fs::create_dir_all(store.shims_dir()).unwrap();
        let foreign = store.shims_dir().join("custom");
        fs::write(&foreign, b"#!/bin/sh\necho user-script\n").unwrap();

        let spec = ShimSpec {
            command: "custom".into(),
            snapshot: None,
            guest_dir: "/work".into(),
            net: false,
            read_only: false,
        };
        assert!(add_shim(&store, "custom", spec, Path::new("cowsh")).is_err());
        assert!(!remove_shim(&store, "custom").unwrap());
        assert!(foreign.is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shim_rewrites_host_cwd_and_flag_paths_into_guest_dir() {
        let (root, _store) = temp_store("rewrite");
        fs::create_dir_all(root.join("src")).unwrap();
        let cwd = fs::canonicalize(&root).unwrap();
        let file_arg = cwd.join("src/main.c").to_string_lossy().into_owned();
        let flag_arg = format!("--output={}", cwd.join("build/app").display());

        let spec = ShimSpec {
            command: "gcc".into(),
            snapshot: None,
            guest_dir: "/work".into(),
            net: false,
            read_only: false,
        };
        let cmd = build_shim_guest_command(
            &spec,
            &[
                "-O2".into(),
                file_arg,
                flag_arg,
                cwd.to_string_lossy().into_owned(),
                "/etc/hosts".into(),
            ],
            &cwd,
        );
        assert_eq!(
            cmd,
            "cd '/work' && exec 'gcc' '-O2' '/work/src/main.c' '--output=/work/build/app' '/work' '/etc/hosts'"
        );

        // Deep nonexistent path under host_cwd rewrites, while `..` escape does not.
        let deep = cwd.join("a/b/c/new.o").to_string_lossy().into_owned();
        assert_eq!(rewrite_host_arg(&deep, &cwd, "/work"), "/work/a/b/c/new.o");
        let escape = format!("{}/nonexistent/../../etc/passwd", cwd.display());
        assert_eq!(rewrite_host_arg(&escape, &cwd, "/work"), escape);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shim_rejects_symlinks_marker_spoofing_control_chars_and_case_collisions() {
        let (root, store) = temp_store("hardening");
        assert!(validate_shim_alias("-flag").is_err());
        assert!(validate_shim_alias(".hidden").is_err());
        assert!(validate_shim_alias("SHIMS.JSON").is_err());
        assert!(default_alias_for_command("gcc\r\nevil").is_err());
        assert!(default_alias_for_command("-exec").is_err());

        fs::create_dir_all(store.shims_dir()).unwrap();
        let real = root.join("real-target");
        fs::write(&real, format!("{SHIM_SCRIPT_HEADER}echo ok\n")).unwrap();
        let sym = store.shims_dir().join("sym");
        std::os::unix::fs::symlink(&real, &sym).unwrap();
        assert!(!is_cowsh_shim_file(&sym));

        let spoof = store.shims_dir().join("spoof");
        fs::write(&spoof, format!("#!/bin/sh\necho '{SHIM_SCRIPT_MARKER}'\n")).unwrap();
        assert!(!is_cowsh_shim_file(&spoof));

        let spec = ShimSpec {
            command: "tool".into(),
            snapshot: None,
            guest_dir: "/work".into(),
            net: false,
            read_only: false,
        };
        assert!(add_shim(&store, "sym", spec.clone(), Path::new("cowsh")).is_err());
        assert!(add_shim(&store, "spoof", spec.clone(), Path::new("cowsh")).is_err());

        add_shim(&store, "MyTool", spec.clone(), Path::new("cowsh")).unwrap();
        assert!(add_shim(&store, "mytool", spec, Path::new("cowsh")).is_err());

        // Replacing managed script with foreign file preserves registry entry on remove_shim.
        let tool_path = store.shims_dir().join("MyTool");
        fs::write(&tool_path, b"#!/bin/sh\necho user-owned\n").unwrap();
        assert!(!remove_shim(&store, "MyTool").unwrap());
        assert!(get_shim(&store, "MyTool").unwrap().is_some());
        assert!(tool_path.is_file());

        let _ = fs::remove_dir_all(&root);
    }
}
