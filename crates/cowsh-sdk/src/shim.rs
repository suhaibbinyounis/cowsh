use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::shell_single_quote;
use crate::store::{Store, validate_name};

pub const DEFAULT_SHIM_GUEST_DIR: &str = "/work";
const SHIM_SCRIPT_MARKER: &str = "# cowsh-shim v1";
const SHIM_REGISTRY_FILE: &str = "shims.json";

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

/// Validates a host shim executable name (single safe filename inside `$COWSH_HOME/shims/`).
pub fn validate_shim_alias(alias: &str) -> io::Result<()> {
    if alias.is_empty()
        || alias == "."
        || alias == ".."
        || alias == SHIM_REGISTRY_FILE
        || alias.len() > 64
        || !alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "invalid shim alias `{alias}`; use 1..=64 ASCII letters, digits, `.`, `-`, `_`, or `+`"
            ),
        ));
    }
    Ok(())
}

/// Derives the default host alias from a guest command (using its basename if it contains `/`).
pub fn default_alias_for_command(command: &str) -> io::Result<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shim command must be non-empty and single-line",
        ));
    }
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

fn save_registry(store: &Store, reg: &ShimRegistry) -> io::Result<()> {
    let dir = store.shims_dir();
    fs::create_dir_all(&dir)?;
    let path = registry_path(store);
    let tmp = dir.join(format!(".{SHIM_REGISTRY_FILE}.{}.tmp", std::process::id()));
    let json = serde_json::to_vec_pretty(reg).map_err(io::Error::other)?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Registers a shim in `$COWSH_HOME/shims/shims.json` and writes its executable wrapper script.
pub fn add_shim(
    store: &Store,
    alias: &str,
    spec: ShimSpec,
    cowsh_bin: &Path,
) -> io::Result<PathBuf> {
    validate_shim_alias(alias)?;
    if spec.command.trim().is_empty() || spec.command.contains('\0') || spec.command.contains('\n')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shim command must be non-empty and single-line",
        ));
    }
    if !spec.guest_dir.starts_with('/') || spec.guest_dir.contains('\0') {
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
    let shim_path = dir.join(alias);
    if shim_path.exists() {
        let existing = fs::read_to_string(&shim_path).unwrap_or_default();
        if !existing.contains(SHIM_SCRIPT_MARKER) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "refusing to overwrite non-cowsh file at {}",
                    shim_path.display()
                ),
            ));
        }
    }

    let mut reg = load_registry(store)?;
    reg.shims.insert(alias.to_owned(), spec);
    save_registry(store, &reg)?;

    let quoted_bin = shell_single_quote(&cowsh_bin.to_string_lossy());
    let quoted_alias = shell_single_quote(alias);
    let script = format!(
        "#!/bin/sh\n{SHIM_SCRIPT_MARKER}\nif [ -z \"${{COWSH_BIN:-}}\" ]; then\n    COWSH_BIN={quoted_bin}\nfi\nif [ ! -x \"$COWSH_BIN\" ]; then\n    COWSH_BIN=\"cowsh\"\nfi\nexec \"$COWSH_BIN\" shim exec {quoted_alias} -- \"$@\"\n"
    );
    let tmp_script = dir.join(format!(".{alias}.{}.tmp", std::process::id()));
    fs::write(&tmp_script, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_script, fs::Permissions::from_mode(0o755))?;
    }
    fs::rename(&tmp_script, &shim_path)?;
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
    let mut reg = load_registry(store)?;
    let existed = reg.shims.remove(alias).is_some();
    if existed {
        save_registry(store, &reg)?;
    }
    let shim_path = store.shims_dir().join(alias);
    if shim_path.is_file() {
        let content = fs::read_to_string(&shim_path).unwrap_or_default();
        if content.contains(SHIM_SCRIPT_MARKER) {
            let _ = fs::remove_file(&shim_path);
            return Ok(true);
        }
    }
    Ok(existed)
}

fn rewrite_single_path(value: &str, host_prefixes: &[String], guest_dir: &str) -> Option<String> {
    let guest_trimmed = guest_dir.trim_end_matches('/');
    let guest_base = if guest_trimmed.is_empty() {
        "/"
    } else {
        guest_trimmed
    };
    for prefix in host_prefixes {
        if value == prefix {
            return Some(guest_base.to_owned());
        }
        if let Some(rest) = value.strip_prefix(prefix)
            && let Some(rel) = rest.strip_prefix('/')
        {
            if guest_base == "/" {
                return Some(format!("/{rel}"));
            }
            return Some(format!("{guest_base}/{rel}"));
        }
    }
    None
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
    if let Some(rewritten) = rewrite_single_path(value, prefixes, guest_dir) {
        return Some(rewritten);
    }
    if !value.starts_with('/') {
        return None;
    }
    let path = Path::new(value);
    if let Ok(canon) = fs::canonicalize(path) {
        let canon_str = canon.to_string_lossy();
        if let Some(rewritten) = rewrite_single_path(&canon_str, prefixes, guest_dir) {
            return Some(rewritten);
        }
    } else if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        let joined = canon_parent.join(name);
        let joined_str = joined.to_string_lossy();
        if let Some(rewritten) = rewrite_single_path(&joined_str, prefixes, guest_dir) {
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

        let _ = fs::remove_dir_all(&root);
    }
}
