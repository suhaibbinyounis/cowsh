use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cowsh_vmm::snapshot::SnapshotManifest;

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
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(self.snapshots())?;
        fs::create_dir_all(self.root.join("kernels"))?;
        fs::create_dir_all(self.root.join("tmp"))?;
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
