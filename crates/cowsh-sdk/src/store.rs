use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cowsh_vmm::snapshot::SnapshotManifest;

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_DEFAULT_SNAPSHOT_BYTES: u64 = 4096;
const FRESH_TMP_PRUNE_AGE: Duration = Duration::from_secs(3600);
static TEMP_NONCE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn next_temp_nonce() -> u64 {
    TEMP_NONCE.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} exceeds maximum allowed size ({max_bytes} bytes)",
                path.display()
            ),
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} exceeds maximum allowed size ({max_bytes} bytes)",
                path.display()
            ),
        ));
    }
    Ok(buf)
}

pub(crate) fn write_file_atomic_nofollow(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path {} has no parent directory", path.display()),
        )
    })?;
    let fname = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path {} has invalid file name", path.display()),
        )
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut attempt = 0u32;
    let (tmp_path, mut tmp_file) = loop {
        let nonce = next_temp_nonce();
        let candidate = parent.join(format!(
            ".{fname}.tmp-{}-{nanos}-{nonce}",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
                continue;
            }
            Err(e) => return Err(e),
        }
    };
    let write_res = (|| -> io::Result<()> {
        tmp_file.write_all(data)?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        fs::rename(&tmp_path, path)?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn resolve_root_from_env(
    cowsh_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> io::Result<PathBuf> {
    match cowsh_home {
        Some(val) if val.is_empty() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "COWSH_HOME is set but empty",
        )),
        Some(val) => Ok(PathBuf::from(val)),
        None => home
            .map(|h| PathBuf::from(h).join(".cowsh"))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "HOME is not set; set COWSH_HOME")
            }),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OciCacheStats {
    pub path: PathBuf,
    pub blob_count: usize,
    pub total_bytes: u64,
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open() -> io::Result<Self> {
        let root = resolve_root_from_env(std::env::var_os("COWSH_HOME"), std::env::var_os("HOME"))?;
        Ok(Self { root })
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn snapshots(&self) -> PathBuf {
        self.root.join("snapshots")
    }
    pub fn snapshot(&self, name: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        Ok(self.snapshots().join(name))
    }
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }
    pub fn shims_dir(&self) -> PathBuf {
        self.root.join("shims")
    }
    pub fn ide_dir(&self) -> PathBuf {
        self.root.join("ide")
    }
    pub fn apps_dir(&self) -> PathBuf {
        self.root.join("apps")
    }
    pub fn oci_cache_dir(&self) -> PathBuf {
        self.root.join("cache/oci/sha256")
    }

    pub fn oci_cache_stats(&self) -> io::Result<OciCacheStats> {
        let dir = self.oci_cache_dir();
        let mut stats = OciCacheStats {
            path: dir.clone(),
            blob_count: 0,
            total_bytes: 0,
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(stats),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if !meta.file_type().is_file() {
                continue;
            }
            if entry.path().extension().and_then(|s| s.to_str()) == Some("blob") {
                stats.blob_count += 1;
                stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
            }
        }
        Ok(stats)
    }

    pub fn prune_oci_cache(&self) -> io::Result<OciCacheStats> {
        let dir = self.oci_cache_dir();
        let mut removed = OciCacheStats {
            path: dir.clone(),
            blob_count: 0,
            total_bytes: 0,
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(removed),
            Err(e) => return Err(e),
        };
        let now = SystemTime::now();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if !meta.file_type().is_file() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && name.starts_with('.')
                && name.contains(".tmp-")
                && meta
                    .modified()
                    .ok()
                    .and_then(|mtime| now.duration_since(mtime).ok())
                    .is_some_and(|age| age < FRESH_TMP_PRUNE_AGE)
            {
                continue;
            }
            let len = meta.len();
            if fs::remove_file(&path).is_ok() {
                removed.blob_count += 1;
                removed.total_bytes = removed.total_bytes.saturating_add(len);
            }
        }
        Ok(removed)
    }
    pub fn pool_socket(&self, name: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        Ok(self.run_dir().join(format!("pool-{name}.sock")))
    }
    pub fn pool_pid(&self, name: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        Ok(self.run_dir().join(format!("pool-{name}.pid")))
    }
    pub fn pool_lock(&self, name: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        Ok(self.run_dir().join(format!("coord-{name}.lock")))
    }
    pub fn pool_start_lock(&self, name: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        Ok(self.run_dir().join(format!("start-{name}.lock")))
    }
    pub fn pool_log(&self, name: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        Ok(self.run_dir().join(format!("pool-{name}.log")))
    }
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(self.snapshots())?;
        fs::create_dir_all(self.root.join("kernels"))?;
        fs::create_dir_all(self.tmp_dir())?;
        self.ensure_run_dir()?;
        Ok(())
    }
    pub fn ensure_run_dir(&self) -> io::Result<()> {
        let dir = self.run_dir();
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("run directory {} is not a real directory", dir.display()),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match DirBuilder::new().mode(0o700).create(&dir) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(&dir)?;
                        if !meta.file_type().is_dir() {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("run directory {} is not a real directory", dir.display()),
                            ));
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(e) => return Err(e),
        }
        #[cfg(unix)]
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    pub fn kernel_dir(&self) -> PathBuf {
        self.root.join("kernels/linux-arm64")
    }
    pub fn kernel_default(&self) -> PathBuf {
        self.kernel_dir().join("Image")
    }
    pub fn initrd_default(&self) -> PathBuf {
        self.kernel_dir().join("initramfs.cpio.gz")
    }

    pub fn manifests(&self) -> io::Result<Vec<(String, SnapshotManifest)>> {
        let mut found = Vec::new();
        let entries = match fs::read_dir(self.snapshots()) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(found),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path().join("manifest.json");
            let bytes = match read_regular_file_bounded(&path, MAX_MANIFEST_BYTES) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            };
            let manifest = match serde_json::from_slice(&bytes) {
                Ok(m) => m,
                Err(_) => continue,
            };
            found.push((name, manifest));
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(found)
    }

    pub fn default_snapshot_file(&self) -> PathBuf {
        self.root.join("default-snapshot")
    }

    pub fn configured_default_snapshot(&self) -> Option<String> {
        let bytes =
            read_regular_file_bounded(&self.default_snapshot_file(), MAX_DEFAULT_SNAPSHOT_BYTES)
                .ok()?;
        let raw = String::from_utf8(bytes).ok()?;
        let name = raw.trim();
        if name.is_empty() || name == "default" || validate_name(name).is_err() {
            return None;
        }
        Some(name.to_owned())
    }

    pub fn active_default_snapshot(&self) -> String {
        self.configured_default_snapshot()
            .unwrap_or_else(|| "default".to_owned())
    }

    pub fn set_default_snapshot(&self, name: &str) -> io::Result<()> {
        validate_name(name)?;
        if name == "default" {
            return self.clear_default_snapshot();
        }
        fs::create_dir_all(&self.root)?;
        write_file_atomic_nofollow(
            &self.default_snapshot_file(),
            format!("{name}\n").as_bytes(),
            0o600,
        )
    }

    pub fn clear_default_snapshot(&self) -> io::Result<()> {
        match fs::remove_file(self.default_snapshot_file()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

pub fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.starts_with('.')
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "snapshot name must use 1–64 letters, digits, dot, dash, or underscore and cannot start with '.'",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn default_snapshot_roundtrip_and_reset() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cowsh-store-default-test-{}-{nanos}",
            std::process::id()
        ));
        let store = Store::with_root(&root);

        assert_eq!(store.configured_default_snapshot(), None);
        assert_eq!(store.active_default_snapshot(), "default");

        store.set_default_snapshot("ubuntu").unwrap();
        assert_eq!(
            store.configured_default_snapshot().as_deref(),
            Some("ubuntu")
        );
        assert_eq!(store.active_default_snapshot(), "ubuntu");

        // Invalid names are rejected.
        assert!(store.set_default_snapshot("../escape").is_err());

        // Setting back to "default" clears the file.
        store.set_default_snapshot("default").unwrap();
        assert_eq!(store.configured_default_snapshot(), None);
        assert_eq!(store.active_default_snapshot(), "default");
        assert!(!store.default_snapshot_file().exists());

        // Corrupt/invalid file contents fall back cleanly to "default".
        fs::create_dir_all(&root).unwrap();
        fs::write(store.default_snapshot_file(), "../bad\n").unwrap();
        assert_eq!(store.configured_default_snapshot(), None);
        assert_eq!(store.active_default_snapshot(), "default");

        store.clear_default_snapshot().unwrap();
        assert!(!store.default_snapshot_file().exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn oci_cache_stats_and_prune() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cowsh-store-cache-test-{}-{nanos}",
            std::process::id()
        ));
        let store = Store::with_root(&root);

        let empty = store.oci_cache_stats().unwrap();
        assert_eq!(empty.blob_count, 0);
        assert_eq!(empty.total_bytes, 0);

        fs::create_dir_all(store.oci_cache_dir()).unwrap();
        fs::write(store.oci_cache_dir().join("aaa.blob"), b"hello").unwrap();
        fs::write(store.oci_cache_dir().join("bbb.blob"), b"world!").unwrap();
        fs::write(store.oci_cache_dir().join("tmp.part"), b"partial").unwrap();

        let stats = store.oci_cache_stats().unwrap();
        assert_eq!(stats.blob_count, 2);
        assert_eq!(stats.total_bytes, 11);

        let pruned = store.prune_oci_cache().unwrap();
        assert_eq!(pruned.blob_count, 3);
        assert_eq!(pruned.total_bytes, 18);

        let after = store.oci_cache_stats().unwrap();
        assert_eq!(after.blob_count, 0);
        assert_eq!(after.total_bytes, 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pool_locks_do_not_collide_and_leading_dot_names_rejected() {
        let store = Store::with_root("/tmp/cowsh-lock-collision-test");
        assert_ne!(
            store.pool_lock("foo.start").unwrap(),
            store.pool_start_lock("foo").unwrap()
        );
        assert_ne!(
            store.pool_lock("foo").unwrap(),
            store.pool_start_lock("foo").unwrap()
        );
        assert!(validate_name(".hidden").is_err());
        assert!(validate_name(".").is_err());
        assert!(validate_name("..").is_err());
        assert!(validate_name("valid-snap_1.0").is_ok());
        assert!(resolve_root_from_env(Some("".into()), Some("/Users/x".into())).is_err());
    }

    #[test]
    fn cache_and_default_snapshot_skip_symlinks_and_fresh_tmp_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cowsh-store-symlink-test-{}-{nanos}",
            std::process::id()
        ));
        let store = Store::with_root(&root);
        store.ensure_run_dir().unwrap();
        let mode = fs::symlink_metadata(store.run_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);

        fs::create_dir_all(store.oci_cache_dir()).unwrap();
        let secret = root.join("secret");
        fs::write(&secret, b"keep").unwrap();
        std::os::unix::fs::symlink(&secret, store.oci_cache_dir().join("evil.blob")).unwrap();
        let fresh_tmp = store.oci_cache_dir().join(".abc.tmp-1-2");
        fs::write(&fresh_tmp, b"inflight").unwrap();

        let stats = store.oci_cache_stats().unwrap();
        assert_eq!(stats.blob_count, 0);
        let pruned = store.prune_oci_cache().unwrap();
        assert_eq!(pruned.blob_count, 0);
        assert!(secret.exists());
        assert!(fresh_tmp.exists());

        std::os::unix::fs::symlink(&secret, store.default_snapshot_file()).unwrap();
        assert_eq!(store.configured_default_snapshot(), None);

        let _ = fs::remove_dir_all(&root);
    }
}
