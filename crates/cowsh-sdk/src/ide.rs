use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::shell_single_quote;
use crate::store::{Store, validate_name};

pub const DEFAULT_IDE_GUEST_DIR: &str = "/work";
pub const DEFAULT_IDE_GUEST_PORT: u16 = 2222;
const SSH_CONFIG_FILE: &str = "ssh_config";
const SESSION_FILE: &str = "session.json";
const IDE_LOCK_FILE: &str = ".ide.lock";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct IdeLock {
    file: File,
}

impl IdeLock {
    fn acquire(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock_path = dir.join(IDE_LOCK_FILE);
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

impl Drop for IdeLock {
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
    mode: Option<u32>,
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
        if let Some(m) = mode {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(m);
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
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(m))?;
        }
        fs::rename(&tmp_path, dest)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn validate_host_alias(alias: &str) -> io::Result<()> {
    if alias.is_empty()
        || alias.len() > 128
        || alias.starts_with('-')
        || !alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid SSH host alias `{alias}`"),
        ));
    }
    Ok(())
}

fn validate_ssh_config_path_val(label: &str, value: &str) -> io::Result<()> {
    if value.is_empty()
        || value
            .bytes()
            .any(|b| matches!(b, b'"' | b'\r' | b'\n' | b'\0'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {label} for SSH config"),
        ));
    }
    Ok(())
}

fn escape_ssh_percent(s: &str) -> String {
    s.replace('%', "%%")
}

fn unescape_ssh_percent(s: &str) -> String {
    s.replace("%%", "%")
}

fn validate_ed25519_authorized_key(raw: &str) -> io::Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH public key must be a non-empty single line without control characters",
        ));
    }
    let mut parts = trimmed.split_ascii_whitespace();
    let Some(algo) = parts.next() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH public key is empty",
        ));
    };
    let Some(b64) = parts.next() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH public key is missing key material",
        ));
    };
    if algo != "ssh-ed25519"
        || b64.is_empty()
        || !b64
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH public key must be a single `ssh-ed25519 <base64> [comment]` line",
        ));
    }
    Ok(trimmed)
}

fn validate_session(session: &IdeSession) -> io::Result<()> {
    validate_name(&session.name)?;
    validate_name(&session.snapshot)?;
    validate_host_alias(&session.host_alias)?;
    validate_ssh_config_path_val("key_path", &session.key_path.to_string_lossy())?;
    if !session.guest_dir.starts_with('/') || session.guest_dir.chars().any(|c| c.is_control()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid IDE guest directory `{}`", session.guest_dir),
        ));
    }
    if session.host_port == 0 || session.guest_port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IDE SSH ports must be non-zero",
        ));
    }
    Ok(())
}

fn valid_pid(pid: u32) -> Option<libc::pid_t> {
    i32::try_from(pid).ok().filter(|&p| p > 0)
}

/// Persistent metadata for an active or stopped `cowsh ide` Remote-SSH bridge session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdeSession {
    pub name: String,
    pub host_alias: String,
    pub snapshot: String,
    pub host_path: PathBuf,
    pub guest_dir: String,
    pub read_only: bool,
    pub host_port: u16,
    pub guest_port: u16,
    pub pid: u32,
    pub key_path: PathBuf,
    pub log_path: PathBuf,
}

/// Derives a valid session name from a host directory path.
pub fn derive_session_name(host_path: &Path) -> io::Result<String> {
    let raw = host_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace");
    let mut sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while sanitized.starts_with('.') || sanitized.starts_with('-') {
        sanitized.remove(0);
    }
    if sanitized.is_empty() {
        sanitized = "workspace".to_owned();
    }
    sanitized.truncate(48);
    validate_name(&sanitized)?;
    Ok(sanitized)
}

/// Returns the SSH Host alias (`cowsh-<name>`) for a given IDE session name.
pub fn ssh_host_alias(name: &str) -> String {
    format!("cowsh-{name}")
}

/// Picks an available ephemeral TCP port on `127.0.0.1`.
pub fn pick_free_local_port() -> io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

/// Ensures an Ed25519 SSH keypair exists inside `session_dir` and returns `(private_key, pubkey)`.
pub fn ensure_ssh_keypair(session_dir: &Path) -> io::Result<(PathBuf, String)> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match fs::symlink_metadata(session_dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "session dir `{}` is not a real directory",
                    session_dir.display()
                ),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            builder.create(session_dir)?;
        }
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(session_dir, fs::Permissions::from_mode(0o700))?;
    }
    let key_path = session_dir.join("id_ed25519");
    let pub_path = session_dir.join("id_ed25519.pub");
    for p in [&key_path, &pub_path] {
        if let Ok(meta) = fs::symlink_metadata(p)
            && (meta.file_type().is_symlink() || !meta.is_file())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to use symlink or non-regular file at {}",
                    p.display()
                ),
            ));
        }
    }
    if !key_path.is_file() || !pub_path.is_file() {
        let _ = fs::remove_file(&key_path);
        let _ = fs::remove_file(&pub_path);
        let status = Command::new("/usr/bin/ssh-keygen")
            .args(["-t", "ed25519", "-N", "", "-q", "-C", "cowsh-ide", "-f"])
            .arg(&key_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "ssh-keygen failed with status {status}"
            )));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
    }
    let mut pubkey_raw = String::new();
    File::open(&pub_path)?
        .take(16 * 1024)
        .read_to_string(&mut pubkey_raw)?;
    let pubkey = validate_ed25519_authorized_key(&pubkey_raw)?.to_owned();
    Ok((key_path, pubkey))
}

/// Returns the managed SSH config path at `$COWSH_HOME/ide/ssh_config`.
pub fn ssh_config_path(store: &Store) -> PathBuf {
    store.ide_dir().join(SSH_CONFIG_FILE)
}

/// Returns the session directory for `name` under `$COWSH_HOME/ide/<name>`.
pub fn session_dir(store: &Store, name: &str) -> io::Result<PathBuf> {
    validate_name(name)?;
    Ok(store.ide_dir().join(name))
}

/// Persists `session` atomically and regenerates `$COWSH_HOME/ide/ssh_config`.
pub fn save_session(store: &Store, session: &IdeSession) -> io::Result<()> {
    validate_session(session)?;
    let _lock = IdeLock::acquire(&store.ide_dir())?;
    let dir = session_dir(store, &session.name)?;
    fs::create_dir_all(&dir)?;
    let path = dir.join(SESSION_FILE);
    let json = serde_json::to_vec_pretty(session).map_err(io::Error::other)?;
    write_file_atomic_exclusive(&dir, SESSION_FILE, &json, &path, Some(0o600))?;
    write_ssh_config_locked(store)?;
    Ok(())
}

/// Loads a single IDE session by name.
pub fn load_session(store: &Store, name: &str) -> io::Result<Option<IdeSession>> {
    let path = session_dir(store, name)?.join(SESSION_FILE);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let session: IdeSession = serde_json::from_slice(&bytes).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid IDE session {}: {err}", path.display()),
        )
    })?;
    validate_session(&session)?;
    Ok(Some(session))
}

/// Lists all recorded IDE sessions sorted by name.
pub fn list_sessions(store: &Store) -> io::Result<Vec<IdeSession>> {
    let root = store.ide_dir();
    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path().join(SESSION_FILE);
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if let Ok(session) = serde_json::from_slice::<IdeSession>(&bytes)
            && validate_session(&session).is_ok()
        {
            out.push(session);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Deletes a session record (keeping the directory cleaned up) and updates `ssh_config`.
pub fn remove_session(store: &Store, name: &str) -> io::Result<bool> {
    let dir = session_dir(store, name)?;
    if !dir.exists() {
        return Ok(false);
    }
    let _lock = IdeLock::acquire(&store.ide_dir())?;
    fs::remove_dir_all(&dir)?;
    write_ssh_config_locked(store)?;
    Ok(true)
}

fn matches_cowsh_ide_command(cmdline: &str, expected_name: Option<&str>) -> bool {
    let tokens: Vec<&str> = cmdline.split_ascii_whitespace().collect();
    for i in 1..tokens.len() {
        if tokens[i] != "ide" || tokens.get(i + 1) != Some(&"up") {
            continue;
        }
        let exe_base = Path::new(tokens[i - 1])
            .file_name()
            .and_then(|s| s.to_str());
        if exe_base != Some("cowsh") {
            continue;
        }
        let rest = &tokens[i + 2..];
        if !rest.contains(&"--foreground") {
            continue;
        }
        if let Some(name) = expected_name {
            let mut matched = false;
            let mut j = 0usize;
            while j < rest.len() {
                if rest[j] == "--name" && rest.get(j + 1) == Some(&name) {
                    matched = true;
                    break;
                }
                if let Some(val) = rest[j].strip_prefix("--name=")
                    && val == name
                {
                    matched = true;
                    break;
                }
                j += 1;
            }
            if !matched {
                continue;
            }
        }
        return true;
    }
    false
}

fn is_session_running_for(pid: u32, expected_name: Option<&str>) -> bool {
    let Some(pid_i32) = valid_pid(pid) else {
        return false;
    };
    if !is_pid_alive(pid) {
        return false;
    }
    let Ok(out) = Command::new("/bin/ps")
        .args(["-p", &pid_i32.to_string(), "-o", "command="])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    out.status.success()
        && matches_cowsh_ide_command(&String::from_utf8_lossy(&out.stdout), expected_name)
}

fn terminate_session_pid(pid: u32, expected_name: Option<&str>) {
    let Some(pid_i32) = valid_pid(pid) else {
        return;
    };
    if !is_session_running_for(pid, expected_name) {
        return;
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid_i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !is_pid_alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if is_session_running_for(pid, expected_name) {
            unsafe {
                libc::kill(pid_i32, libc::SIGKILL);
            }
        }
    }
}

/// Terminates a host `cowsh ide up --foreground` process by PID (`SIGTERM`, waiting up to 2s,
/// re-verifying process identity, then `SIGKILL`).
pub fn terminate_pid(pid: u32) {
    terminate_session_pid(pid, None);
}

/// Returns `true` if `pid` is alive and its command line is a `cowsh ide up --foreground` process.
/// Guards against killing an unrelated process if a stale session PID was recycled.
pub fn is_session_running(pid: u32) -> bool {
    is_session_running_for(pid, None)
}

/// Stops all running `cowsh ide` background sessions recorded in `$COWSH_HOME/ide`
/// and removes their session directories. Returns names of live sessions that were stopped.
pub fn stop_all_sessions(store: &Store) -> io::Result<Vec<String>> {
    let sessions = list_sessions(store)?;
    let mut stopped = Vec::new();
    for s in sessions {
        if is_session_running_for(s.pid, Some(&s.name)) {
            terminate_session_pid(s.pid, Some(&s.name));
            stopped.push(s.name.clone());
        }
        let _ = remove_session(store, &s.name);
    }
    Ok(stopped)
}

/// Checks whether a host PID is currently alive.
pub fn is_pid_alive(pid: u32) -> bool {
    let Some(pid_i32) = valid_pid(pid) else {
        return false;
    };
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid_i32, 0) };
        rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Renders OpenSSH `Host` blocks for all valid provided IDE sessions.
pub fn render_ssh_config(sessions: &[IdeSession]) -> String {
    let mut out = String::from("# Managed by cowsh ide — do not edit manually\n");
    for s in sessions {
        let key_raw = s.key_path.to_string_lossy();
        if validate_host_alias(&s.host_alias).is_err()
            || validate_ssh_config_path_val("key_path", &key_raw).is_err()
        {
            continue;
        }
        let key = escape_ssh_percent(&key_raw);
        out.push_str(&format!(
            "\nHost {}\n    HostName 127.0.0.1\n    Port {}\n    User root\n    IdentityFile \"{}\"\n    IdentitiesOnly yes\n    StrictHostKeyChecking no\n    UserKnownHostsFile /dev/null\n    LogLevel ERROR\n",
            s.host_alias, s.host_port, key
        ));
    }
    out
}

fn write_ssh_config_locked(store: &Store) -> io::Result<PathBuf> {
    let dir = store.ide_dir();
    fs::create_dir_all(&dir)?;
    let sessions = list_sessions(store)?;
    let content = render_ssh_config(&sessions);
    let path = ssh_config_path(store);
    write_file_atomic_exclusive(
        &dir,
        SSH_CONFIG_FILE,
        content.as_bytes(),
        &path,
        Some(0o600),
    )?;
    Ok(path)
}

/// Regenerates `$COWSH_HOME/ide/ssh_config` atomically from all current sessions.
pub fn write_ssh_config(store: &Store) -> io::Result<PathBuf> {
    let _lock = IdeLock::acquire(&store.ide_dir())?;
    write_ssh_config_locked(store)
}

fn resolve_ssh_config_target(user_ssh_config: &Path) -> io::Result<(PathBuf, bool, Option<u32>)> {
    match fs::symlink_metadata(user_ssh_config) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::canonicalize(user_ssh_config)?;
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                Some(fs::metadata(&target)?.permissions().mode() & 0o777)
            };
            #[cfg(not(unix))]
            let mode = None;
            Ok((target, true, mode))
        }
        Ok(_) => Ok((user_ssh_config.to_path_buf(), false, Some(0o600))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Ok((user_ssh_config.to_path_buf(), false, Some(0o600)))
        }
        Err(e) => Err(e),
    }
}

/// Idempotently installs `Include "<include_path>"` into `user_ssh_config` without breaking
/// top-level global options (uses `Match all` when appending to a non-empty config).
/// Returns `Ok(true)` if the file was modified, or `Ok(false)` if already included.
pub fn install_ssh_config_include(user_ssh_config: &Path, include_path: &Path) -> io::Result<bool> {
    let inc_raw = include_path.to_string_lossy();
    validate_ssh_config_path_val("include_path", &inc_raw)?;
    let include_line = format!("Include \"{}\"", escape_ssh_percent(&inc_raw));

    let (target_path, is_symlink, target_mode) = resolve_ssh_config_target(user_ssh_config)?;
    let existing = match fs::read_to_string(&target_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if existing
        .lines()
        .any(|line| line_matches_ssh_include(line, &[include_path]))
    {
        return Ok(false);
    }

    let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
    if !is_symlink {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match fs::symlink_metadata(parent) {
            Ok(meta) if !meta.file_type().is_symlink() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                builder.create(parent)?;
            }
            Err(e) => return Err(e),
        }
    }

    let updated = if existing.trim().is_empty() {
        format!("{include_line}\n")
    } else if existing.ends_with('\n') {
        format!("{existing}\nMatch all\n{include_line}\n")
    } else {
        format!("{existing}\n\nMatch all\n{include_line}\n")
    };
    write_file_atomic_exclusive(
        parent,
        "cowsh-ssh-config",
        updated.as_bytes(),
        &target_path,
        target_mode,
    )?;
    Ok(true)
}

fn line_matches_ssh_include(line: &str, include_paths: &[&Path]) -> bool {
    let trimmed = line.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let Some(keyword) = parts.next() else {
        return false;
    };
    if !keyword.eq_ignore_ascii_case("Include") {
        return false;
    }
    let Some(rest) = parts.next() else {
        return false;
    };
    let arg = rest.trim();
    let unquoted = arg
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(arg);
    let unescaped = unescape_ssh_percent(unquoted);
    include_paths.iter().any(|p| {
        let ps = p.to_string_lossy();
        ps == unquoted || ps == unescaped
    })
}

/// Returns `true` if `user_ssh_config` contains an `Include` directive referencing any path in `include_paths`.
pub fn has_ssh_config_include(user_ssh_config: &Path, include_paths: &[&Path]) -> bool {
    let Ok(existing) = fs::read_to_string(user_ssh_config) else {
        return false;
    };
    existing
        .lines()
        .any(|line| line_matches_ssh_include(line, include_paths))
}

/// Removes `Include "<include_path>"` entries matching any path in `include_paths` from
/// `user_ssh_config`, preserving all other host entries and deleting the file if it is a
/// regular file containing only blank lines after removal.
/// Returns `Ok(true)` if `user_ssh_config` was modified or removed.
pub fn uninstall_ssh_config_include(
    user_ssh_config: &Path,
    include_paths: &[&Path],
) -> io::Result<bool> {
    let (target_path, is_symlink, target_mode) = match resolve_ssh_config_target(user_ssh_config) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let existing = match fs::read_to_string(&target_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };

    let mut kept: Vec<&str> = Vec::new();
    let mut removed = false;
    let mut skip_next_blank = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if line_matches_ssh_include(line, include_paths) {
            removed = true;
            skip_next_blank = true;
            // Remove the `Match all` line added specifically to scope this Include.
            if let Some(prev) = kept.last()
                && prev.trim().eq_ignore_ascii_case("Match all")
            {
                kept.pop();
                if let Some(prev_blank) = kept.last()
                    && prev_blank.trim().is_empty()
                {
                    kept.pop();
                }
            }
            continue;
        }
        if skip_next_blank && trimmed.is_empty() {
            skip_next_blank = false;
            continue;
        }
        skip_next_blank = false;
        kept.push(line);
    }

    if !removed {
        return Ok(false);
    }
    if kept.iter().all(|l| l.trim().is_empty()) {
        if !is_symlink {
            fs::remove_file(&target_path)?;
        } else {
            let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
            write_file_atomic_exclusive(
                parent,
                "cowsh-ssh-config",
                b"",
                &target_path,
                target_mode,
            )?;
        }
        return Ok(true);
    }

    let mut updated = kept.join("\n");
    updated.push('\n');
    let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
    write_file_atomic_exclusive(
        parent,
        "cowsh-ssh-config",
        updated.as_bytes(),
        &target_path,
        target_mode,
    )?;
    Ok(true)
}

/// Builds the guest shell command that configures key-only SSH auth and runs `sshd` or `dropbear`
/// in the foreground on `guest_port`.
pub fn build_sshd_guest_command(authorized_key: &str, guest_port: u16, guest_dir: &str) -> String {
    let Ok(valid_key) = validate_ed25519_authorized_key(authorized_key) else {
        return "echo 'cowsh ide: invalid SSH authorized_key (expected single ssh-ed25519 line)' >&2; exit 1".to_owned();
    };
    if !guest_dir.starts_with('/') || guest_dir.chars().any(|c| c.is_control()) {
        return "echo 'cowsh ide: invalid guest mount directory' >&2; exit 1".to_owned();
    }
    let quoted_key = shell_single_quote(valid_key);
    let quoted_dir = shell_single_quote(guest_dir);
    format!(
        "mkdir -p /root/.ssh /run/sshd /etc/ssh {quoted_dir} && \
chmod 700 /root/.ssh && \
printf '%s\\n' {quoted_key} > /root/.ssh/authorized_keys && \
chmod 600 /root/.ssh/authorized_keys && \
if [ -x /usr/sbin/sshd ] || command -v sshd >/dev/null 2>&1; then \
  SSHD=$(command -v sshd || echo /usr/sbin/sshd); \
  if command -v ssh-keygen >/dev/null 2>&1; then ssh-keygen -A >/dev/null 2>&1 || true; fi; \
  exec \"$SSHD\" -D -e -p {guest_port} \
    -o ListenAddress=0.0.0.0 \
    -o PermitRootLogin=yes \
    -o PasswordAuthentication=no \
    -o KbdInteractiveAuthentication=no \
    -o ChallengeResponseAuthentication=no \
    -o UsePAM=no \
    -o PubkeyAuthentication=yes \
    -o AuthorizedKeysFile=/root/.ssh/authorized_keys \
    -o PidFile=/run/sshd.pid; \
elif command -v dropbear >/dev/null 2>&1; then \
  exec dropbear -F -E -R -p {guest_port} -s; \
else \
  echo 'cowsh ide: neither sshd nor dropbear is installed in this snapshot.' >&2; \
  echo 'Install OpenSSH inside the snapshot first (e.g. `apk add openssh-server` on Alpine or `apt-get install -y openssh-server` on Debian/Ubuntu).' >&2; \
  exit 127; \
fi"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cowsh-ide-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ide_session_crud_and_ssh_config_generation() {
        let root = temp_dir("crud");
        let store = Store::with_root(&root);
        let session = IdeSession {
            name: "my-app".into(),
            host_alias: ssh_host_alias("my-app"),
            snapshot: "debian".into(),
            host_path: PathBuf::from("/Users/sby/Projects/my-app"),
            guest_dir: "/work".into(),
            read_only: false,
            host_port: 22220,
            guest_port: DEFAULT_IDE_GUEST_PORT,
            pid: std::process::id(),
            key_path: root.join("ide/my-app/id_ed25519"),
            log_path: root.join("ide/my-app/vm.log"),
        };

        save_session(&store, &session).unwrap();
        assert_eq!(
            load_session(&store, "my-app").unwrap(),
            Some(session.clone())
        );
        assert_eq!(list_sessions(&store).unwrap(), vec![session]);

        let cfg = fs::read_to_string(ssh_config_path(&store)).unwrap();
        assert!(cfg.contains("Host cowsh-my-app"));
        assert!(cfg.contains("Port 22220"));
        assert!(cfg.contains("IdentitiesOnly yes"));

        assert!(remove_session(&store, "my-app").unwrap());
        assert_eq!(load_session(&store, "my-app").unwrap(), None);
        let cfg_after = fs::read_to_string(ssh_config_path(&store)).unwrap();
        assert!(!cfg_after.contains("Host cowsh-my-app"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn install_ssh_config_include_is_idempotent_and_preserves_existing() {
        let root = temp_dir("ssh-include");
        let user_cfg = root.join("dot-ssh/config");
        let inc_path = root.join("cowsh/ide/ssh_config");
        fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
        fs::write(&user_cfg, "Host github.com\n    User git\n").unwrap();

        assert!(install_ssh_config_include(&user_cfg, &inc_path).unwrap());
        assert!(!install_ssh_config_include(&user_cfg, &inc_path).unwrap());
        let body = fs::read_to_string(&user_cfg).unwrap();
        assert!(body.contains("Host github.com"));
        assert!(body.ends_with(&format!("Match all\nInclude \"{}\"\n", inc_path.display())));

        // Removing the Include restores the original config verbatim and is idempotent.
        assert!(has_ssh_config_include(&user_cfg, &[&inc_path]));
        assert!(uninstall_ssh_config_include(&user_cfg, &[&inc_path]).unwrap());
        assert!(!has_ssh_config_include(&user_cfg, &[&inc_path]));
        assert!(!uninstall_ssh_config_include(&user_cfg, &[&inc_path]).unwrap());
        assert_eq!(
            fs::read_to_string(&user_cfg).unwrap(),
            "Host github.com\n    User git\n"
        );

        // Case-insensitive directive, extra whitespace, and tilde paths are also matched.
        let tilde_path = Path::new("~/.cowsh/ide/ssh_config");
        fs::write(
            &user_cfg,
            "include   ~/.cowsh/ide/ssh_config\n\nHost github.com\n    User git\n",
        )
        .unwrap();
        assert!(has_ssh_config_include(&user_cfg, &[tilde_path]));
        assert!(uninstall_ssh_config_include(&user_cfg, &[tilde_path]).unwrap());
        assert_eq!(
            fs::read_to_string(&user_cfg).unwrap(),
            "Host github.com\n    User git\n"
        );

        // When cowsh was the only entry in ~/.ssh/config, uninstall removes the empty file.
        let solo_cfg = root.join("dot-ssh/solo_config");
        assert!(install_ssh_config_include(&solo_cfg, &inc_path).unwrap());
        assert!(solo_cfg.is_file());
        assert!(uninstall_ssh_config_include(&solo_cfg, &[&inc_path]).unwrap());
        assert!(!solo_cfg.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_sshd_guest_command_embeds_key_and_supports_openssh_and_dropbear() {
        let cmd = build_sshd_guest_command("ssh-ed25519 AAAAC3Nza cowsh-ide", 2222, "/work");
        assert!(cmd.contains("authorized_keys"));
        assert!(cmd.contains("ssh-ed25519 AAAAC3Nza cowsh-ide"));
        assert!(cmd.contains("-p 2222"));
        assert!(cmd.contains("dropbear -F -E -R -p 2222 -s"));
        assert_eq!(
            derive_session_name(Path::new("/Users/sby/Projects/My App!")).unwrap(),
            "my-app-"
        );
    }

    #[test]
    fn ensure_ssh_keypair_generates_valid_ed25519_key() {
        let root = temp_dir("keygen");
        let (key_path, pubkey) = ensure_ssh_keypair(&root).unwrap();
        assert!(key_path.is_file());
        assert!(pubkey.starts_with("ssh-ed25519 "));
        // Second call reuses the existing keypair verbatim.
        let (_, pubkey2) = ensure_ssh_keypair(&root).unwrap();
        assert_eq!(pubkey, pubkey2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ssh_config_injection_pid_overflow_and_command_matching_guards() {
        let evil = IdeSession {
            name: "bad".into(),
            host_alias: "cowsh-bad\nProxyCommand id".into(),
            snapshot: "debian".into(),
            host_path: PathBuf::from("/tmp"),
            guest_dir: "/work".into(),
            read_only: false,
            host_port: 22222,
            guest_port: 2222,
            pid: 1,
            key_path: PathBuf::from("/tmp/\"evil\nMatch all"),
            log_path: PathBuf::from("/tmp/vm.log"),
        };
        let rendered = render_ssh_config(&[evil]);
        assert!(!rendered.contains("ProxyCommand"));
        assert!(!rendered.contains("Match all"));

        let percent_key = IdeSession {
            name: "pct".into(),
            host_alias: "cowsh-pct".into(),
            snapshot: "debian".into(),
            host_path: PathBuf::from("/tmp"),
            guest_dir: "/work".into(),
            read_only: false,
            host_port: 22223,
            guest_port: 2222,
            pid: 1,
            key_path: PathBuf::from("/tmp/100%/id_ed25519"),
            log_path: PathBuf::from("/tmp/vm.log"),
        };
        assert!(
            render_ssh_config(&[percent_key]).contains("IdentityFile \"/tmp/100%%/id_ed25519\"")
        );

        let root = temp_dir("ssh-inject");
        let cfg = root.join("config");
        assert!(install_ssh_config_include(&cfg, Path::new("/tmp/a\"b\nProxyCommand x")).is_err());

        // pid_t overflow (> i32::MAX) and pid 0 must never be accepted.
        assert_eq!(valid_pid(0), None);
        assert_eq!(valid_pid(u32::MAX), None);
        assert_eq!(valid_pid((i32::MAX as u32) + 1), None);
        assert!(!is_pid_alive(u32::MAX));
        assert!(!is_session_running(u32::MAX));

        // Exact command-line matching rejects substring spoofs and wrong session names.
        assert!(matches_cowsh_ide_command(
            "/usr/local/bin/cowsh ide up /work --name demo -s debian --port 2222 --guest-dir /work --foreground",
            Some("demo")
        ));
        assert!(!matches_cowsh_ide_command(
            "/usr/local/bin/cowsh ide up /work --name other --foreground",
            Some("demo")
        ));
        assert!(!matches_cowsh_ide_command(
            "/usr/bin/python3 my_cowsh_script.py",
            None
        ));

        // Authorized key rejects command= options and newlines.
        let bad_cmd =
            build_sshd_guest_command("command=\"id\" ssh-ed25519 AAAAC3Nza", 2222, "/work");
        assert!(bad_cmd.contains("exit 1"));
        assert!(!bad_cmd.contains("authorized_keys"));

        let _ = fs::remove_dir_all(&root);
    }
}
