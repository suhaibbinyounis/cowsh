use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cowsh_vmm::snapshot::SnapshotManifest;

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
        let root = std::env::var_os("COWSH_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cowsh")))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "HOME is not set; set COWSH_HOME")
            })?;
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
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if !meta.is_file() {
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
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if !meta.is_file() {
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
        Ok(self.run_dir().join(format!("pool-{name}.lock")))
    }
    pub fn pool_start_lock(&self, name: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        Ok(self.run_dir().join(format!("pool-{name}.start.lock")))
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
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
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
            let bytes = match fs::read(path) {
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
        let raw = fs::read_to_string(self.default_snapshot_file()).ok()?;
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
        fs::write(self.default_snapshot_file(), format!("{name}\n"))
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
        || name == "."
        || name == ".."
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "snapshot name must use 1–64 letters, digits, dot, dash, or underscore",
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
}
