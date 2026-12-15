use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use cowsh_vmm::ext4::create_ext4_from_dir;
use cowsh_vmm::sha256::sha256_file_hex;
use serde_json::Value;

const DOCKER_HUB_REGISTRY: &str = "registry-1.docker.io";

/// Built-in curated Linux distribution preset backed by an official `linux/arm64` OCI image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DistroPreset {
    pub name: &'static str,
    pub image: &'static str,
    pub description: &'static str,
    pub default_ram_mb: usize,
    pub default_disk_mb: u64,
}

pub const DISTRO_PRESETS: &[DistroPreset] = &[
    DistroPreset {
        name: "alpine",
        image: "alpine:3.21",
        description: "Alpine Linux 3.21 (musl, apk, ultra-lightweight)",
        default_ram_mb: 256,
        default_disk_mb: 1024,
    },
    DistroPreset {
        name: "ubuntu",
        image: "ubuntu:24.04",
        description: "Ubuntu 24.04 LTS Noble (apt, bash, glibc)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
    DistroPreset {
        name: "debian",
        image: "debian:12-slim",
        description: "Debian 12 Bookworm Slim (apt, glibc)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
    DistroPreset {
        name: "fedora",
        image: "fedora:41",
        description: "Fedora 41 (dnf, modern toolchain)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
    DistroPreset {
        name: "rocky",
        image: "rockylinux:9",
        description: "Rocky Linux 9 (dnf, RHEL-compatible)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
    DistroPreset {
        name: "opensuse",
        image: "opensuse/tumbleweed:latest",
        description: "openSUSE Tumbleweed (zypper, rolling)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
];

/// Looks up a built-in distro preset by short name (case-insensitive).
pub fn lookup_distro_preset(name: &str) -> Option<&'static DistroPreset> {
    let needle = name.trim().to_ascii_lowercase();
    DISTRO_PRESETS.iter().find(|p| p.name == needle)
}

const ACCEPT_MANIFEST_HEADERS: &str = concat!(
    "application/vnd.oci.image.index.v1+json, ",
    "application/vnd.docker.distribution.manifest.list.v2+json, ",
    "application/vnd.oci.image.manifest.v1+json, ",
    "application/vnd.docker.distribution.manifest.v2+json"
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciImageRef {
    pub registry: String,
    pub repository: String,
    pub reference: String,
}

impl OciImageRef {
    pub fn display_ref(&self) -> String {
        if self.reference.starts_with("sha256:") {
            format!("{}/{}@{}", self.registry, self.repository, self.reference)
        } else {
            format!("{}/{}:{}", self.registry, self.repository, self.reference)
        }
    }
}

/// Parses a Docker / OCI image reference (e.g. `alpine:3.20`, `ubuntu:24.04`,
/// `ghcr.io/org/image:tag`, `quay.io/org/img@sha256:...`).
pub fn parse_image_ref(raw: &str) -> io::Result<OciImageRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains("..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid OCI image reference `{raw}`"),
        ));
    }

    let (name_part, reference) = if let Some((name, digest)) = trimmed.split_once('@') {
        if digest.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("empty digest in OCI image reference `{raw}`"),
            ));
        }
        (name, digest.to_owned())
    } else {
        // Split tag only on a colon after the last '/'.
        let last_slash = trimmed.rfind('/');
        let last_colon = trimmed.rfind(':');
        match (last_slash, last_colon) {
            (Some(s), Some(c)) if c > s => (&trimmed[..c], trimmed[c + 1..].to_owned()),
            (None, Some(c)) => (&trimmed[..c], trimmed[c + 1..].to_owned()),
            _ => (trimmed, "latest".to_owned()),
        }
    };

    if name_part.is_empty() || reference.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid OCI image reference `{raw}`"),
        ));
    }

    let (registry, repository) = match name_part.split_once('/') {
        Some((first, rest))
            if first.contains('.') || first.contains(':') || first == "localhost" =>
        {
            let reg = match first {
                "docker.io" | "index.docker.io" => DOCKER_HUB_REGISTRY.to_owned(),
                other => other.to_owned(),
            };
            let repo = if reg == DOCKER_HUB_REGISTRY && !rest.contains('/') {
                format!("library/{rest}")
            } else {
                rest.to_owned()
            };
            (reg, repo)
        }
        Some(_) => (DOCKER_HUB_REGISTRY.to_owned(), name_part.to_owned()),
        None => (
            DOCKER_HUB_REGISTRY.to_owned(),
            format!("library/{name_part}"),
        ),
    };

    if repository.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("missing repository in OCI image reference `{raw}`"),
        ));
    }

    Ok(OciImageRef {
        registry,
        repository,
        reference,
    })
}

/// Parses an HTTP `WWW-Authenticate: Bearer realm="...",service="...",scope="..."` challenge.
pub fn parse_www_authenticate_bearer(
    header_value: &str,
) -> Option<(String, Option<String>, Option<String>)> {
    let trimmed = header_value.trim();
    let rest = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))?;
    let mut realm = None;
    let mut service = None;
    let mut scope = None;

    let mut cur = rest;
    while !cur.is_empty() {
        cur = cur.trim_start_matches([',', ' ']);
        let Some((key, after_eq)) = cur.split_once('=') else {
            break;
        };
        let key = key.trim();
        let (val, next) = if let Some(quoted) = after_eq.strip_prefix('"') {
            let end = quoted.find('"')?;
            (&quoted[..end], &quoted[end + 1..])
        } else {
            match after_eq.find(',') {
                Some(idx) => (&after_eq[..idx], &after_eq[idx + 1..]),
                None => (after_eq.trim(), ""),
            }
        };
        match key {
            "realm" => realm = Some(val.to_owned()),
            "service" => service = Some(val.to_owned()),
            "scope" => scope = Some(val.to_owned()),
            _ => {}
        }
        cur = next;
    }

    realm.map(|r| (r, service, scope))
}

/// Selects the `linux/arm64` manifest digest from an OCI Image Index or Docker Manifest List v2.
pub fn select_arm64_manifest_digest(index: &Value) -> Option<String> {
    let manifests = index.get("manifests")?.as_array()?;
    let mut fallback_arm64 = None;
    for entry in manifests {
        let Some(platform) = entry.get("platform") else {
            continue;
        };
        let os = platform.get("os").and_then(Value::as_str).unwrap_or("");
        let arch = platform
            .get("architecture")
            .and_then(Value::as_str)
            .unwrap_or("");
        if os == "linux" && arch == "arm64" {
            let digest = entry.get("digest").and_then(Value::as_str)?.to_owned();
            let variant = platform
                .get("variant")
                .and_then(Value::as_str)
                .unwrap_or("");
            if variant.is_empty() || variant == "v8" {
                return Some(digest);
            }
            if fallback_arm64.is_none() {
                fallback_arm64 = Some(digest);
            }
        }
    }
    fallback_arm64
}

/// Pulls an OCI image (`linux/arm64`) and packs its flattened rootfs into a sparse ext4 image.
/// Returns `(parsed_ref, final_disk_size_bytes)`.
pub fn import_oci_image_to_ext4(
    image_ref: &str,
    dest_ext4: &Path,
    size_bytes: Option<u64>,
    progress: &mut dyn Write,
) -> io::Result<(OciImageRef, u64)> {
    let parsed = parse_image_ref(image_ref)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work_dir = std::env::temp_dir().join(format!("cowsh-oci-{}-{nanos}", std::process::id()));
    let rootfs_dir = work_dir.join("rootfs");
    let blobs_dir = work_dir.join("blobs");
    fs::create_dir_all(&rootfs_dir)?;
    fs::create_dir_all(&blobs_dir)?;

    let res = (|| -> io::Result<u64> {
        let _ = writeln!(progress, "Resolving OCI image {}...", parsed.display_ref());
        let token = fetch_registry_token(&parsed)?;
        let manifest_url = format!(
            "https://{}/v2/{}/manifests/{}",
            parsed.registry, parsed.repository, parsed.reference
        );
        let mut manifest_json = fetch_json_with_token(&manifest_url, token.as_deref())?;

        // If this is a multi-arch index / manifest list, resolve the linux/arm64 manifest.
        if manifest_json.get("manifests").is_some() {
            let digest = select_arm64_manifest_digest(&manifest_json).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "OCI image `{}` does not publish a linux/arm64 manifest",
                        parsed.display_ref()
                    ),
                )
            })?;
            validate_sha256_digest(&digest)?;
            let _ = writeln!(progress, "  selected linux/arm64 manifest {digest}");
            let arch_url = format!(
                "https://{}/v2/{}/manifests/{digest}",
                parsed.registry, parsed.repository
            );
            manifest_json = fetch_json_with_token(&arch_url, token.as_deref())?;
        }

        let layers = manifest_json
            .get("layers")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "OCI manifest for `{}` contains no layers",
                        parsed.display_ref()
                    ),
                )
            })?;

        for (idx, layer) in layers.iter().enumerate() {
            let digest = layer.get("digest").and_then(Value::as_str).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "layer missing digest")
            })?;
            validate_sha256_digest(digest)?;
            let layer_size = layer.get("size").and_then(Value::as_u64).unwrap_or(0);
            let _ = writeln!(
                progress,
                "  pulling layer {}/{} ({:.1} MiB) {digest}...",
                idx + 1,
                layers.len(),
                layer_size as f64 / (1024.0 * 1024.0)
            );
            let blob_path = blobs_dir.join(format!("layer-{idx}.tar"));
            let blob_url = format!(
                "https://{}/v2/{}/blobs/{digest}",
                parsed.registry, parsed.repository
            );
            download_blob(&blob_url, token.as_deref(), &blob_path)?;
            verify_blob_digest(&blob_path, digest)?;
            apply_oci_whiteouts_and_extract_layer(&blob_path, &rootfs_dir)?;
            let _ = fs::remove_file(&blob_path);
        }

        prepare_distro_rootfs(&rootfs_dir)?;
        let _ = writeln!(
            progress,
            "Packing rootfs into sparse ext4 image {}...",
            dest_ext4.display()
        );
        create_ext4_from_dir(dest_ext4, &rootfs_dir, size_bytes)
    })();

    remove_tree_force(&work_dir);
    res.map(|final_size| (parsed, final_size))
}

/// Validates that an OCI digest has the form `sha256:<64 hex chars>` and returns the hex slice.
pub fn validate_sha256_digest(digest: &str) -> io::Result<&str> {
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported OCI digest `{digest}` (expected sha256:...)"),
        ));
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed OCI sha256 digest `{digest}`"),
        ));
    }
    Ok(hex)
}

/// Verifies that `blob_path` matches the expected `sha256:<hex>` OCI digest.
pub fn verify_blob_digest(blob_path: &Path, digest: &str) -> io::Result<()> {
    let expected = validate_sha256_digest(digest)?;
    let actual = sha256_file_hex(blob_path)?;
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "OCI layer digest mismatch for {}: expected sha256:{expected}, got sha256:{actual}",
                blob_path.display()
            ),
        ));
    }
    Ok(())
}

fn remove_tree_force(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fn make_dirs_writable(dir: &Path) {
        if let Ok(meta) = fs::symlink_metadata(dir) {
            if !meta.file_type().is_dir() {
                return;
            }
            let mode = meta.permissions().mode();
            if (mode & 0o700) != 0o700 {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700));
            }
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    make_dirs_writable(&entry.path());
                }
            }
        }
    }
    make_dirs_writable(root);
    let _ = fs::remove_dir_all(root);
}

fn fetch_registry_token(parsed: &OciImageRef) -> io::Result<Option<String>> {
    let ping_url = format!(
        "https://{}/v2/{}/manifests/{}",
        parsed.registry, parsed.repository, parsed.reference
    );
    let output = Command::new("curl")
        .args([
            "-sS",
            "-D",
            "-",
            "-o",
            "/dev/null",
            "-H",
            &format!("Accept: {ACCEPT_MANIFEST_HEADERS}"),
            "--",
            &ping_url,
        ])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "curl registry probe failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let headers = String::from_utf8_lossy(&output.stdout);
    let auth_header = headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("www-authenticate") {
            Some(v.trim().to_owned())
        } else {
            None
        }
    });
    let Some(challenge) = auth_header else {
        return Ok(None);
    };
    let Some((realm, service, scope)) = parse_www_authenticate_bearer(&challenge) else {
        return Ok(None);
    };
    if !realm.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing non-HTTPS OCI bearer auth realm `{realm}`"),
        ));
    }

    let mut token_url = realm;
    let mut sep = if token_url.contains('?') { '&' } else { '?' };
    if let Some(svc) = service {
        token_url.push(sep);
        token_url.push_str("service=");
        token_url.push_str(&svc);
        sep = '&';
    }
    let scope_val = scope.unwrap_or_else(|| format!("repository:{}:pull", parsed.repository));
    token_url.push(sep);
    token_url.push_str("scope=");
    token_url.push_str(&scope_val);

    let tok_out = Command::new("curl")
        .args(["-fsSL", "--", &token_url])
        .output()?;
    if !tok_out.status.success() {
        return Err(io::Error::other(format!(
            "failed to obtain OCI bearer token: {}",
            String::from_utf8_lossy(&tok_out.stderr).trim()
        )));
    }
    let body: Value = serde_json::from_slice(&tok_out.stdout)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let token = body
        .get("token")
        .or_else(|| body.get("access_token"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(token)
}

fn fetch_json_with_token(url: &str, token: Option<&str>) -> io::Result<Value> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "-H", &format!("Accept: {ACCEPT_MANIFEST_HEADERS}")]);
    if let Some(tok) = token {
        cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
    }
    cmd.arg("--").arg(url);
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "failed to fetch OCI manifest from {url}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn download_blob(url: &str, token: Option<&str>, dest: &Path) -> io::Result<()> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL"]);
    if let Some(tok) = token {
        cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
    }
    cmd.arg("-o").arg(dest).arg("--").arg(url);
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "failed to download OCI layer blob {url}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Applies OCI whiteout markers (`.wh.<name>` and `.wh..wh..opq`) from `layer_tar` to `rootfs_dir`
/// and extracts the layer contents safely without requiring root privileges.
pub fn apply_oci_whiteouts_and_extract_layer(
    layer_tar: &Path,
    rootfs_dir: &Path,
) -> io::Result<()> {
    let list_out = Command::new("tar").arg("-tf").arg(layer_tar).output()?;
    if !list_out.status.success() {
        return Err(io::Error::other(format!(
            "tar -tf failed on OCI layer {}: {}",
            layer_tar.display(),
            String::from_utf8_lossy(&list_out.stderr).trim()
        )));
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    apply_whiteout_paths(listing.lines(), rootfs_dir)?;

    let extract_out = Command::new("tar")
        .arg("-xf")
        .arg(layer_tar)
        .arg("-C")
        .arg(rootfs_dir)
        .args([
            "--no-same-owner",
            "--exclude=.wh.*",
            "--exclude=*/.wh.*",
            "--exclude=dev/*",
            "--exclude=./dev/*",
        ])
        .output()?;
    if !extract_out.status.success() {
        return Err(io::Error::other(format!(
            "tar -xf failed on OCI layer {}: {}",
            layer_tar.display(),
            String::from_utf8_lossy(&extract_out.stderr).trim()
        )));
    }
    Ok(())
}

/// Resolves `rel_dir` under `rootfs_dir` while verifying that no path component is a symlink.
/// Returns `Ok(None)` if any component does not exist or is not a directory, and `Err(InvalidData)`
/// if any component is a symlink (preventing symlink-escape host deletions).
fn resolve_safe_subdir(
    rootfs_dir: &Path,
    rel_dir: Option<&Path>,
) -> io::Result<Option<std::path::PathBuf>> {
    let mut cur = rootfs_dir.to_path_buf();
    let Some(rel) = rel_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(Some(cur));
    };
    for comp in rel.components() {
        let std::path::Component::Normal(seg) = comp else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe OCI whiteout parent path `{}`", rel.display()),
            ));
        };
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "refusing OCI whiteout through symlink directory `{}`",
                        cur.display()
                    ),
                ));
            }
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Ok(None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        }
    }
    Ok(Some(cur))
}

/// Processes OCI whiteout entries (`.wh..wh..opq` and `.wh.<target>`) against `rootfs_dir`.
pub fn apply_whiteout_paths<'a>(
    entries: impl Iterator<Item = &'a str>,
    rootfs_dir: &Path,
) -> io::Result<()> {
    for raw in entries {
        let norm = raw.trim().trim_start_matches("./").trim_end_matches('/');
        let path = Path::new(norm);
        if norm.is_empty()
            || path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::RootDir
                )
            })
        {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname == ".wh..wh..opq" {
            let Some(target_dir) = resolve_safe_subdir(rootfs_dir, path.parent())? else {
                continue;
            };
            if let Ok(meta) = fs::symlink_metadata(&target_dir)
                && meta.file_type().is_dir()
            {
                for child in fs::read_dir(&target_dir)? {
                    let child_path = child?.path();
                    if let Ok(cmeta) = fs::symlink_metadata(&child_path) {
                        if cmeta.file_type().is_dir() {
                            remove_tree_force(&child_path);
                        } else {
                            let _ = fs::remove_file(&child_path);
                        }
                    }
                }
            }
        } else if let Some(victim) = fname.strip_prefix(".wh.") {
            if victim.is_empty() || victim.contains('/') || victim == ".." {
                continue;
            }
            let Some(parent_dir) = resolve_safe_subdir(rootfs_dir, path.parent())? else {
                continue;
            };
            let target = parent_dir.join(victim);
            if let Ok(meta) = fs::symlink_metadata(&target) {
                if meta.file_type().is_dir() {
                    remove_tree_force(&target);
                } else {
                    let _ = fs::remove_file(&target);
                }
            }
        }
    }
    Ok(())
}

/// Applies small distro-compatibility fixes to an extracted OCI rootfs before packing into ext4.
pub fn prepare_distro_rootfs(rootfs_dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    // Debian/Ubuntu `apt` drops privileges to `_apt` by default, which can fail when tar
    // layers were unpacked unprivileged on macOS. Also disable heavy recommended/suggested
    // packages and keep non-interactive conffile defaults so package installs stay fast and lean.
    let apt_dir = rootfs_dir.join("etc/apt");
    if apt_dir.is_dir() {
        let conf_d = apt_dir.join("apt.conf.d");
        fs::create_dir_all(&conf_d)?;
        fs::write(
            conf_d.join("99cowsh"),
            concat!(
                "APT::Sandbox::User \"root\";\n",
                "APT::Install-Recommends \"false\";\n",
                "APT::Install-Suggests \"false\";\n",
                "Dpkg::Options {\n",
                "    \"--force-confdef\";\n",
                "    \"--force-confold\";\n",
                "};\n",
            ),
        )?;
    }

    // Ensure `/etc/hosts` resolves localhost and cowsh even offline.
    let etc_dir = rootfs_dir.join("etc");
    if etc_dir.is_dir() {
        ensure_hosts_contains_cowsh(&etc_dir.join("hosts"))?;
    }

    // Ensure `/tmp` (sticky 01777) and `/root` exist.
    let tmp_dir = rootfs_dir.join("tmp");
    fs::create_dir_all(&tmp_dir)?;
    let _ = fs::set_permissions(&tmp_dir, fs::Permissions::from_mode(0o1777));
    let root_home = rootfs_dir.join("root");
    fs::create_dir_all(&root_home)?;
    Ok(())
}

fn ensure_hosts_contains_cowsh(hosts: &Path) -> io::Result<()> {
    let existing = match fs::read(hosts) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => return fs::write(hosts, b"127.0.0.1 localhost cowsh\n::1 localhost\n"),
    };
    let text = String::from_utf8_lossy(&existing);
    let has_cowsh = text.lines().any(|line| {
        line.split('#')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .any(|tok| tok == "cowsh")
    });
    if has_cowsh {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.ends_with(b"\n") {
        updated.push(b'\n');
    }
    updated.extend_from_slice(b"127.0.0.1 cowsh\n");
    fs::write(hosts, updated)
}

/// Helper to create a minimal tar layer in tests.
#[cfg(test)]
fn _create_test_file(path: &Path, data: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut f = fs::File::create(path).unwrap();
    f.write_all(data).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_hub_and_custom_oci_refs() {
        assert_eq!(
            parse_image_ref("alpine").unwrap(),
            OciImageRef {
                registry: "registry-1.docker.io".into(),
                repository: "library/alpine".into(),
                reference: "latest".into(),
            }
        );
        assert_eq!(
            parse_image_ref("ubuntu:24.04").unwrap(),
            OciImageRef {
                registry: "registry-1.docker.io".into(),
                repository: "library/ubuntu".into(),
                reference: "24.04".into(),
            }
        );
        assert_eq!(
            parse_image_ref("ghcr.io/owner/app:v1.2").unwrap(),
            OciImageRef {
                registry: "ghcr.io".into(),
                repository: "owner/app".into(),
                reference: "v1.2".into(),
            }
        );
        assert_eq!(
            parse_image_ref("quay.io/org/tool@sha256:deadbeef").unwrap(),
            OciImageRef {
                registry: "quay.io".into(),
                repository: "org/tool".into(),
                reference: "sha256:deadbeef".into(),
            }
        );
        assert!(parse_image_ref("").is_err());
        assert!(parse_image_ref("../evil:latest").is_err());
    }

    #[test]
    fn parses_bearer_challenge_and_selects_arm64_manifest() {
        let hdr = r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/alpine:pull""#;
        let (realm, service, scope) = parse_www_authenticate_bearer(hdr).unwrap();
        assert_eq!(realm, "https://auth.docker.io/token");
        assert_eq!(service.as_deref(), Some("registry.docker.io"));
        assert_eq!(scope.as_deref(), Some("repository:library/alpine:pull"));

        let index = serde_json::json!({
            "manifests": [
                { "digest": "sha256:amd64", "platform": { "os": "linux", "architecture": "amd64" } },
                { "digest": "sha256:arm64v8", "platform": { "os": "linux", "architecture": "arm64", "variant": "v8" } }
            ]
        });
        assert_eq!(
            select_arm64_manifest_digest(&index).as_deref(),
            Some("sha256:arm64v8")
        );
    }

    #[test]
    fn applies_oci_whiteout_and_opaque_directory_markers() {
        let root = std::env::temp_dir().join(format!("cowsh-oci-wh-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        _create_test_file(&root.join("etc/keep.conf"), b"ok");
        _create_test_file(&root.join("etc/old.conf"), b"remove");
        _create_test_file(&root.join("var/cache/a"), b"1");
        _create_test_file(&root.join("var/cache/b"), b"2");

        apply_whiteout_paths(
            ["./etc/.wh.old.conf", "var/cache/.wh..wh..opq"].into_iter(),
            &root,
        )
        .unwrap();

        assert!(root.join("etc/keep.conf").exists());
        assert!(!root.join("etc/old.conf").exists());
        assert!(!root.join("var/cache/a").exists());
        assert!(!root.join("var/cache/b").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn looks_up_builtin_distro_presets_and_prepares_rootfs() {
        let ubuntu = lookup_distro_preset("Ubuntu").expect("ubuntu preset");
        assert_eq!(ubuntu.image, "ubuntu:24.04");
        assert_eq!(ubuntu.default_disk_mb, 4096);
        assert!(lookup_distro_preset("alpine").is_some());
        assert!(lookup_distro_preset("nonexistent").is_none());

        let root = std::env::temp_dir().join(format!("cowsh-distro-prep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("etc/apt")).unwrap();
        prepare_distro_rootfs(&root).unwrap();

        let apt_conf = fs::read_to_string(root.join("etc/apt/apt.conf.d/99cowsh")).unwrap();
        assert!(apt_conf.contains("APT::Sandbox::User \"root\";"));
        assert!(apt_conf.contains("APT::Install-Recommends \"false\";"));
        assert!(apt_conf.contains("APT::Install-Suggests \"false\";"));
        assert!(apt_conf.contains("--force-confold"));
        let hosts = fs::read_to_string(root.join("etc/hosts")).unwrap();
        assert!(hosts.contains("127.0.0.1 localhost cowsh"));
        assert!(root.join("tmp").is_dir());
        assert!(root.join("root").is_dir());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_distro_rootfs_appends_cowsh_to_existing_hosts() {
        let root = std::env::temp_dir().join(format!("cowsh-hosts-append-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("etc")).unwrap();
        let hosts_path = root.join("etc/hosts");
        fs::write(&hosts_path, b"# cowsh comment\n127.0.0.1 localhost").unwrap();

        prepare_distro_rootfs(&root).unwrap();
        let once = fs::read_to_string(&hosts_path).unwrap();
        assert_eq!(
            once,
            "# cowsh comment\n127.0.0.1 localhost\n127.0.0.1 cowsh\n"
        );

        // Idempotent on second run.
        prepare_distro_rootfs(&root).unwrap();
        let twice = fs::read_to_string(&hosts_path).unwrap();
        assert_eq!(twice, once);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn whiteout_rejects_symlink_escape_without_deleting_host_files() {
        let base = std::env::temp_dir().join(format!("cowsh-oci-symesc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("rootfs");
        let outside = base.join("host_secret");
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("keep.txt");
        fs::write(&secret, b"do-not-delete").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("etc/escape")).unwrap();

        let err_file =
            apply_whiteout_paths(["etc/escape/.wh.keep.txt"].into_iter(), &root).unwrap_err();
        assert_eq!(err_file.kind(), io::ErrorKind::InvalidData);
        assert!(secret.exists());

        let err_opq =
            apply_whiteout_paths(["etc/escape/.wh..wh..opq"].into_iter(), &root).unwrap_err();
        assert_eq!(err_opq.kind(), io::ErrorKind::InvalidData);
        assert!(secret.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn verifies_oci_blob_sha256_and_rejects_tampered_or_malformed_digests() {
        let path = std::env::temp_dir().join(format!("cowsh-oci-sha-{}", std::process::id()));
        fs::write(&path, b"abc").unwrap();

        verify_blob_digest(
            &path,
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        .unwrap();

        let mismatch = verify_blob_digest(
            &path,
            "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        )
        .unwrap_err();
        assert_eq!(mismatch.kind(), io::ErrorKind::InvalidData);

        assert!(validate_sha256_digest("sha512:deadbeef").is_err());
        assert!(validate_sha256_digest("sha256:not-hex").is_err());

        let _ = fs::remove_file(&path);
    }
}
