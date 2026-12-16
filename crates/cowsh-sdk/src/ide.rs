use std::fs;
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::shell_single_quote;
use crate::store::{Store, validate_name};

pub const DEFAULT_IDE_GUEST_DIR: &str = "/work";
pub const DEFAULT_IDE_GUEST_PORT: u16 = 2222;
const SSH_CONFIG_FILE: &str = "ssh_config";
const SESSION_FILE: &str = "session.json";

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
    fs::create_dir_all(session_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(session_dir, fs::Permissions::from_mode(0o700));
    }
    let key_path = session_dir.join("id_ed25519");
    let pub_path = session_dir.join("id_ed25519.pub");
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
        }
    }
    let pubkey = fs::read_to_string(&pub_path)?.trim().to_owned();
    if pubkey.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("empty SSH public key at {}", pub_path.display()),
        ));
    }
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
    let dir = session_dir(store, &session.name)?;
    fs::create_dir_all(&dir)?;
    let path = dir.join(SESSION_FILE);
    let tmp = dir.join(format!(".{SESSION_FILE}.{}.tmp", std::process::id()));
    let json = serde_json::to_vec_pretty(session).map_err(io::Error::other)?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, &path)?;
    write_ssh_config(store)?;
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
    let session = serde_json::from_slice(&bytes).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid IDE session {}: {err}", path.display()),
        )
    })?;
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
        if let Ok(session) = serde_json::from_slice::<IdeSession>(&bytes) {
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
    fs::remove_dir_all(&dir)?;
    write_ssh_config(store)?;
    Ok(true)
}

/// Terminates a host process by PID (`SIGTERM`, waiting up to 2s, then `SIGKILL`).
pub fn terminate_pid(pid: u32) {
    if pid == 0 || !is_pid_alive(pid) {
        return;
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !is_pid_alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }
}

/// Returns `true` if `pid` is alive and its command line belongs to a `cowsh` process.
/// Guards against killing an unrelated process if a stale session PID was recycled.
pub fn is_session_running(pid: u32) -> bool {
    if !is_pid_alive(pid) {
        return false;
    }
    let Ok(out) = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).contains("cowsh")
}

/// Stops all running `cowsh ide` background sessions recorded in `$COWSH_HOME/ide`
/// and removes their session directories. Returns names of live sessions that were stopped.
pub fn stop_all_sessions(store: &Store) -> io::Result<Vec<String>> {
    let sessions = list_sessions(store)?;
    let mut stopped = Vec::new();
    for s in sessions {
        if is_session_running(s.pid) {
            terminate_pid(s.pid);
            stopped.push(s.name.clone());
        }
        let _ = remove_session(store, &s.name);
    }
    Ok(stopped)
}

/// Checks whether a host PID is currently alive.
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Renders OpenSSH `Host` blocks for all provided IDE sessions.
pub fn render_ssh_config(sessions: &[IdeSession]) -> String {
    let mut out = String::from("# Managed by cowsh ide — do not edit manually\n");
    for s in sessions {
        let key = s.key_path.to_string_lossy();
        out.push_str(&format!(
            "\nHost {}\n    HostName 127.0.0.1\n    Port {}\n    User root\n    IdentityFile \"{}\"\n    IdentitiesOnly yes\n    StrictHostKeyChecking no\n    UserKnownHostsFile /dev/null\n    LogLevel ERROR\n",
            s.host_alias, s.host_port, key
        ));
    }
    out
}

/// Regenerates `$COWSH_HOME/ide/ssh_config` atomically from all current sessions.
pub fn write_ssh_config(store: &Store) -> io::Result<PathBuf> {
    let dir = store.ide_dir();
    fs::create_dir_all(&dir)?;
    let sessions = list_sessions(store)?;
    let content = render_ssh_config(&sessions);
    let path = ssh_config_path(store);
    let tmp = dir.join(format!(".{SSH_CONFIG_FILE}.{}.tmp", std::process::id()));
    fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Idempotently prepends `Include "<include_path>"` at the top of `user_ssh_config`.
/// Returns `Ok(true)` if the file was modified, or `Ok(false)` if already included.
pub fn install_ssh_config_include(user_ssh_config: &Path, include_path: &Path) -> io::Result<bool> {
    let include_line = format!("Include \"{}\"", include_path.to_string_lossy());
    let existing = match fs::read_to_string(user_ssh_config) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if existing.lines().any(|line| line.trim() == include_line) {
        return Ok(false);
    }
    if let Some(parent) = user_ssh_config.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let updated = if existing.is_empty() {
        format!("{include_line}\n")
    } else {
        format!("{include_line}\n\n{existing}")
    };
    fs::write(user_ssh_config, updated)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(user_ssh_config, fs::Permissions::from_mode(0o600));
    }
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
    include_paths
        .iter()
        .any(|p| p.to_string_lossy() == unquoted)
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
/// `user_ssh_config`, preserving all other host entries and deleting the file if empty.
/// Returns `Ok(true)` if `user_ssh_config` was modified or removed.
pub fn uninstall_ssh_config_include(
    user_ssh_config: &Path,
    include_paths: &[&Path],
) -> io::Result<bool> {
    let existing = match fs::read_to_string(user_ssh_config) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };

    let mut kept = Vec::new();
    let mut removed = false;
    let mut skip_next_blank = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if line_matches_ssh_include(line, include_paths) {
            removed = true;
            skip_next_blank = true;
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
        fs::remove_file(user_ssh_config)?;
        return Ok(true);
    }

    let mut updated = kept.join("\n");
    updated.push('\n');
    let parent = user_ssh_config.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".cowsh-ssh-config.{}.tmp", std::process::id()));
    fs::write(&tmp, updated)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, user_ssh_config)?;
    Ok(true)
}

/// Builds the guest shell command that configures key-only SSH auth and runs `sshd` or `dropbear`
/// in the foreground on `guest_port`.
pub fn build_sshd_guest_command(authorized_key: &str, guest_port: u16, guest_dir: &str) -> String {
    let quoted_key = shell_single_quote(authorized_key.trim());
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
        assert!(body.starts_with(&format!("Include \"{}\"", inc_path.display())));
        assert!(body.contains("Host github.com"));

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
}
