use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, ToSocketAddrs};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use cowsh_vmm::ext4::create_ext4_from_dir;
use cowsh_vmm::sha256::{Sha256, sha256_file_hex, sha256_hex};
use serde_json::Value;

use crate::store::{Store, next_temp_nonce, read_regular_file_bounded};

const DOCKER_HUB_REGISTRY: &str = "registry-1.docker.io";
const MAX_CONCURRENT_LAYER_PULLS: usize = 4;
const MAX_JSON_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LAYER_COUNT: usize = 256;
const MAX_LAYER_BLOB_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_LAYER_DECOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_LAYER_ENTRIES: usize = 200_000;
const MAX_TAR_META_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HOSTS_BYTES: u64 = 1024 * 1024;
const MAX_DOCKER_CONFIG_BYTES: u64 = 1024 * 1024;

struct WorkDirGuard(PathBuf);

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        remove_tree_force(&self.0);
    }
}

fn create_private_temp_dir(label: &str) -> io::Result<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir();
    let mut attempt = 0u32;
    loop {
        let nonce = next_temp_nonce();
        let candidate = base.join(format!(
            "cowsh-{label}-{}-{nanos}-{nonce}",
            std::process::id()
        ));
        match DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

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
        name: "kali",
        image: "kalilinux/kali-rolling:latest",
        description: "Kali Linux Rolling (apt, security & pentesting)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
    DistroPreset {
        name: "void",
        image: "ghcr.io/void-linux/void-glibc:latest",
        description: "Void Linux (xbps, glibc, fast rolling)",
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
        name: "alma",
        image: "almalinux:9",
        description: "AlmaLinux 9 (dnf, RHEL-compatible enterprise)",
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
    DistroPreset {
        name: "centos",
        image: "quay.io/centos/centos:stream9",
        description: "CentOS Stream 9 (dnf, upstream RHEL stream)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
    DistroPreset {
        name: "amazon",
        image: "amazonlinux:2023",
        description: "Amazon Linux 2023 (dnf, AWS cloud-native)",
        default_ram_mb: 512,
        default_disk_mb: 4096,
    },
    DistroPreset {
        name: "oracle",
        image: "oraclelinux:9",
        description: "Oracle Linux 9 (dnf, enterprise Linux)",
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

fn validate_oci_registry(reg: &str) -> bool {
    if reg.is_empty()
        || reg.starts_with('.')
        || reg.ends_with('.')
        || reg.starts_with(':')
        || reg.contains("..")
    {
        return false;
    }
    let (host, port) = if let Some((h, p)) = reg.rsplit_once(':') {
        if h.contains(':') {
            return false;
        }
        let Ok(port_num) = p.parse::<u16>() else {
            return false;
        };
        if port_num == 0 {
            return false;
        }
        (h, Some(port_num))
    } else {
        (reg, None)
    };
    let _ = port;
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
}

fn validate_oci_repository(repo: &str) -> bool {
    if repo.is_empty() || repo.starts_with('/') || repo.ends_with('/') {
        return false;
    }
    repo.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

fn validate_oci_reference(reference: &str) -> bool {
    !reference.is_empty()
        && reference != "."
        && reference != ".."
        && reference
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
}

/// Parses a Docker / OCI image reference (e.g. `alpine:3.20`, `ubuntu:24.04`,
/// `ghcr.io/org/image:tag`, `quay.io/org/img@sha256:...`).
pub fn parse_image_ref(raw: &str) -> io::Result<OciImageRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('%')
        || trimmed.contains('\\')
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

    if !validate_oci_registry(&registry)
        || !validate_oci_repository(&repository)
        || !validate_oci_reference(&reference)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid OCI image reference `{raw}`"),
        ));
    }

    Ok(OciImageRef {
        registry,
        repository,
        reference,
    })
}

fn validate_header_token(s: &str) -> io::Result<()> {
    if s.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "refusing control character in HTTP header value",
        ));
    }
    Ok(())
}

fn percent_encode_query_value(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Parses an HTTP `WWW-Authenticate: Bearer realm="...",service="...",scope="..."` challenge.
pub fn parse_www_authenticate_bearer(
    header_value: &str,
) -> Option<(String, Option<String>, Option<String>)> {
    let trimmed = header_value.trim();
    let rest = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        &trimmed[7..]
    } else {
        return None;
    };
    let mut realm = None;
    let mut service = None;
    let mut scope = None;

    let mut cur = rest;
    while !cur.is_empty() {
        cur = cur.trim_start_matches([',', ' ', '\t']);
        if cur.is_empty() {
            break;
        }
        let Some((key, after_eq)) = cur.split_once('=') else {
            break;
        };
        let key = key.trim();
        let (val, next) = if let Some(quoted) = after_eq.strip_prefix('"') {
            let mut decoded = String::new();
            let mut chars = quoted.char_indices();
            let mut closed = false;
            let mut rest_idx = quoted.len();
            while let Some((idx, ch)) = chars.next() {
                if ch == '\\' {
                    let (_, esc) = chars.next()?;
                    decoded.push(esc);
                } else if ch == '"' {
                    rest_idx = idx + 1;
                    closed = true;
                    break;
                } else {
                    decoded.push(ch);
                }
            }
            if !closed {
                return None;
            }
            (decoded, &quoted[rest_idx..])
        } else {
            match after_eq.find(',') {
                Some(idx) => (after_eq[..idx].trim().to_owned(), &after_eq[idx + 1..]),
                None => (after_eq.trim().to_owned(), ""),
            }
        };
        if validate_header_token(&val).is_err() {
            return None;
        }
        if key.eq_ignore_ascii_case("realm") {
            realm = Some(val);
        } else if key.eq_ignore_ascii_case("service") {
            service = Some(val);
        } else if key.eq_ignore_ascii_case("scope") {
            scope = Some(val);
        }
        cur = next;
    }

    realm.map(|r| (r, service, scope))
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(v4));
            }
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

fn validate_auth_realm_url(realm: &str) -> io::Result<(String, u16)> {
    if !realm.starts_with("https://") || realm.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing non-HTTPS or malformed OCI bearer auth realm `{realm}`"),
        ));
    }
    let after = &realm["https://".len()..];
    let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "refusing OCI bearer auth realm with empty host or userinfo",
        ));
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((h, tail)) = rest.split_once(']') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed IPv6 host in OCI bearer auth realm",
            ));
        };
        let port = if tail.is_empty() {
            443
        } else if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid port in auth realm")
            })?
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed authority in auth realm",
            ));
        };
        (h.to_owned(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid port in auth realm")
        })?;
        (h.to_owned(), port)
    } else {
        (authority.to_owned(), 443)
    };
    if host.is_empty() || port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid host or port in OCI bearer auth realm",
        ));
    }
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing local OCI bearer auth realm host `{host}`"),
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_disallowed_ip(ip)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing private/loopback/link-local OCI bearer auth realm `{host}`"),
        ));
    }
    Ok((host, port))
}

fn resolve_and_pin_realm_host(host: &str, port: u16) -> io::Result<Option<String>> {
    if host.parse::<IpAddr>().is_ok() {
        return Ok(None);
    }
    let addrs: Vec<_> = (host, port).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("OCI bearer auth realm `{host}` did not resolve"),
        ));
    }
    for addr in &addrs {
        if is_disallowed_ip(addr.ip()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "refusing OCI bearer auth realm `{host}` resolving to disallowed IP {}",
                    addr.ip()
                ),
            ));
        }
    }
    Ok(Some(format!("{host}:{port}:{}", addrs[0].ip())))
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

fn is_allowed_layer_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "application/vnd.oci.image.layer.v1.tar"
            | "application/vnd.oci.image.layer.v1.tar+gzip"
            | "application/vnd.oci.image.layer.v1.tar+zstd"
            | "application/vnd.oci.image.layer.nondistributable.v1.tar"
            | "application/vnd.oci.image.layer.nondistributable.v1.tar+gzip"
            | "application/vnd.oci.image.layer.nondistributable.v1.tar+zstd"
            | "application/vnd.docker.image.rootfs.diff.tar"
            | "application/vnd.docker.image.rootfs.diff.tar.gzip"
            | "application/vnd.docker.image.rootfs.foreign.diff.tar.gzip"
    )
}

fn verify_bytes_digest(bytes: &[u8], digest: &str, label: &str) -> io::Result<()> {
    let expected = validate_sha256_digest(digest)?;
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("OCI {label} digest mismatch: expected sha256:{expected}, got sha256:{actual}"),
        ));
    }
    Ok(())
}

/// Pulls an OCI image (`linux/arm64`) using `store` for the persistent OCI layer cache and packs
/// its flattened rootfs into a sparse ext4 image.
pub fn import_oci_image_to_ext4_with_store(
    store: &Store,
    image_ref: &str,
    dest_ext4: &Path,
    size_bytes: Option<u64>,
    progress: &mut dyn Write,
) -> io::Result<(OciImageRef, u64)> {
    import_oci_image_inner(Some(store), image_ref, dest_ext4, size_bytes, progress)
}

/// Pulls an OCI image (`linux/arm64`) and packs its flattened rootfs into a sparse ext4 image.
/// Returns `(parsed_ref, final_disk_size_bytes)`.
pub fn import_oci_image_to_ext4(
    image_ref: &str,
    dest_ext4: &Path,
    size_bytes: Option<u64>,
    progress: &mut dyn Write,
) -> io::Result<(OciImageRef, u64)> {
    let store = Store::open().ok();
    import_oci_image_inner(store.as_ref(), image_ref, dest_ext4, size_bytes, progress)
}

fn import_oci_image_inner(
    store: Option<&Store>,
    image_ref: &str,
    dest_ext4: &Path,
    size_bytes: Option<u64>,
    progress: &mut dyn Write,
) -> io::Result<(OciImageRef, u64)> {
    let parsed = parse_image_ref(image_ref)?;
    if parsed.reference.starts_with("sha256:") {
        validate_sha256_digest(&parsed.reference)?;
    }
    let work_dir = create_private_temp_dir("oci")?;
    let _work_guard = WorkDirGuard(work_dir.clone());
    let rootfs_dir = work_dir.join("rootfs");
    let blobs_dir = work_dir.join("blobs");
    DirBuilder::new().mode(0o700).create(&rootfs_dir)?;
    DirBuilder::new().mode(0o700).create(&blobs_dir)?;

    let res = (|| -> io::Result<u64> {
        let _ = writeln!(progress, "Resolving OCI image {}...", parsed.display_ref());
        let auth = fetch_registry_auth(&parsed)?;
        let manifest_url = format!(
            "https://{}/v2/{}/manifests/{}",
            parsed.registry, parsed.repository, parsed.reference
        );
        let manifest_bytes =
            fetch_json_bytes_with_auth(&manifest_url, auth.as_ref(), MAX_JSON_BYTES)?;
        if parsed.reference.starts_with("sha256:") {
            verify_bytes_digest(&manifest_bytes, &parsed.reference, "manifest")?;
        }
        let mut manifest_json: Value = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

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
            let arch_bytes = fetch_json_bytes_with_auth(&arch_url, auth.as_ref(), MAX_JSON_BYTES)?;
            verify_bytes_digest(&arch_bytes, &digest, "linux/arm64 manifest")?;
            manifest_json = serde_json::from_slice(&arch_bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }

        // Validate image config digest and confirm os=linux, architecture=arm64.
        let config_desc = manifest_json
            .get("config")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "OCI manifest for `{}` is missing config descriptor",
                        parsed.display_ref()
                    ),
                )
            })?;
        let config_digest = config_desc
            .get("digest")
            .and_then(Value::as_str)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "config missing digest"))?;
        validate_sha256_digest(config_digest)?;
        let config_size = config_desc.get("size").and_then(Value::as_u64).unwrap_or(0);
        if config_size > MAX_CONFIG_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("OCI image config exceeds {MAX_CONFIG_BYTES} bytes"),
            ));
        }
        let config_limit = if config_size > 0 {
            config_size
        } else {
            MAX_CONFIG_BYTES
        };
        let config_url = format!(
            "https://{}/v2/{}/blobs/{config_digest}",
            parsed.registry, parsed.repository
        );
        let config_bytes = fetch_json_bytes_with_auth(&config_url, auth.as_ref(), config_limit)?;
        if config_size > 0 && config_bytes.len() as u64 != config_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "OCI config size mismatch: expected {config_size}, got {}",
                    config_bytes.len()
                ),
            ));
        }
        verify_bytes_digest(&config_bytes, config_digest, "image config")?;
        let config_json: Value = serde_json::from_slice(&config_bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let cfg_os = config_json.get("os").and_then(Value::as_str).unwrap_or("");
        let cfg_arch = config_json
            .get("architecture")
            .and_then(Value::as_str)
            .unwrap_or("");
        if cfg_os != "linux" || cfg_arch != "arm64" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "OCI image `{}` config platform is {cfg_os}/{cfg_arch} (expected linux/arm64)",
                    parsed.display_ref()
                ),
            ));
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
        if layers.len() > MAX_LAYER_COUNT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "OCI manifest has too many layers ({} > {MAX_LAYER_COUNT})",
                    layers.len()
                ),
            ));
        }

        struct LayerSpec {
            digest: String,
            size: u64,
            url: String,
        }
        let mut layer_specs = Vec::with_capacity(layers.len());
        for layer in layers {
            let digest = layer.get("digest").and_then(Value::as_str).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "layer missing digest")
            })?;
            validate_sha256_digest(digest)?;
            let media_type = layer
                .get("mediaType")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "layer missing mediaType")
                })?;
            if !is_allowed_layer_media_type(media_type) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unsupported OCI layer mediaType `{media_type}`"),
                ));
            }
            let size = layer.get("size").and_then(Value::as_u64).unwrap_or(0);
            if size > MAX_LAYER_BLOB_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "OCI layer {digest} exceeds maximum size ({size} > {MAX_LAYER_BLOB_BYTES})"
                    ),
                ));
            }
            let url = format!(
                "https://{}/v2/{}/blobs/{digest}",
                parsed.registry, parsed.repository
            );
            layer_specs.push(LayerSpec {
                digest: digest.to_owned(),
                size,
                url,
            });
        }

        let (cache_dir, persistent_cache) = resolve_oci_cache_dir(store, &blobs_dir);
        type LayerFetchSlot = Option<io::Result<(PathBuf, bool)>>;
        let results: Mutex<Vec<LayerFetchSlot>> =
            Mutex::new((0..layer_specs.len()).map(|_| None).collect());
        let next_idx = AtomicUsize::new(0);
        let abort = AtomicBool::new(false);
        let worker_count = layer_specs.len().clamp(1, MAX_CONCURRENT_LAYER_PULLS);

        thread::scope(|scope| {
            for _ in 0..worker_count {
                let specs = &layer_specs;
                let cache = &cache_dir;
                let auth_ref = auth.as_ref();
                let next = &next_idx;
                let out = &results;
                let abort_ref = &abort;
                scope.spawn(move || {
                    loop {
                        if abort_ref.load(Ordering::Acquire) {
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        if idx >= specs.len() {
                            break;
                        }
                        let spec = &specs[idx];
                        let res =
                            ensure_cached_blob(cache, &spec.url, auth_ref, &spec.digest, spec.size);
                        if res.is_err() {
                            abort_ref.store(true, Ordering::Release);
                        }
                        if let Ok(mut guard) = out.lock() {
                            guard[idx] = Some(res);
                        }
                    }
                });
            }
        });

        let fetched = results
            .into_inner()
            .map_err(|_| io::Error::other("OCI layer download state poisoned"))?;
        let mut resolved_blobs = Vec::with_capacity(layer_specs.len());
        let mut blob_refcounts: HashMap<PathBuf, usize> = HashMap::new();
        for (idx, item) in fetched.into_iter().enumerate() {
            let (blob_path, was_cached) = item.ok_or_else(|| {
                io::Error::other(format!(
                    "aborted or missing download result for OCI layer {idx}"
                ))
            })??;
            *blob_refcounts.entry(blob_path.clone()).or_insert(0) += 1;
            resolved_blobs.push((blob_path, was_cached));
        }

        for (idx, ((blob_path, was_cached), spec)) in
            resolved_blobs.into_iter().zip(&layer_specs).enumerate()
        {
            let action = if was_cached { "cached" } else { "pulled" };
            let _ = writeln!(
                progress,
                "  layer {}/{} ({action}, {:.1} MiB) {}",
                idx + 1,
                layer_specs.len(),
                spec.size as f64 / (1024.0 * 1024.0),
                spec.digest
            );
            apply_oci_whiteouts_and_extract_layer(&blob_path, &rootfs_dir)?;
            if !persistent_cache && let Some(count) = blob_refcounts.get_mut(&blob_path) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    let _ = fs::remove_file(&blob_path);
                }
            }
        }

        prepare_distro_rootfs(&rootfs_dir)?;
        let _ = writeln!(
            progress,
            "Packing rootfs into sparse ext4 image {}...",
            dest_ext4.display()
        );
        create_ext4_from_dir(dest_ext4, &rootfs_dir, size_bytes)
    })();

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

pub(crate) fn remove_tree_force(root: &Path) {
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum RegistryAuth {
    Bearer(String),
    Basic(String),
}

impl RegistryAuth {
    fn header_value(&self) -> String {
        match self {
            Self::Bearer(tok) => format!("Authorization: Bearer {tok}"),
            Self::Basic(b64) => format!("Authorization: Basic {b64}"),
        }
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn docker_config_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("DOCKER_CONFIG")
        && !dir.trim().is_empty()
    {
        return Some(PathBuf::from(dir).join("config.json"));
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".docker").join("config.json"))
}

fn registry_lookup_keys(registry: &str) -> Vec<String> {
    let norm = registry
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let mut keys = vec![
        norm.to_owned(),
        format!("https://{norm}"),
        format!("https://{norm}/v1/"),
    ];
    if norm == DOCKER_HUB_REGISTRY || norm == "docker.io" || norm == "index.docker.io" {
        for alias in [
            "https://index.docker.io/v1/",
            "index.docker.io",
            "docker.io",
            DOCKER_HUB_REGISTRY,
        ] {
            if !keys.iter().any(|k| k == alias) {
                keys.push(alias.to_owned());
            }
        }
    }
    keys
}

fn query_docker_credential_helper(helper: &str, server: &str) -> Option<String> {
    if helper.is_empty()
        || !helper
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    let mut child = Command::new(format!("docker-credential-{helper}"))
        .arg("get")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(server.as_bytes());
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&output.stdout).ok()?;
    let user = parsed.get("Username").and_then(Value::as_str).unwrap_or("");
    let secret = parsed.get("Secret").and_then(Value::as_str).unwrap_or("");
    if user.is_empty() && secret.is_empty() {
        return None;
    }
    Some(base64_encode(format!("{user}:{secret}").as_bytes()))
}

fn load_docker_basic_auth_from_config(
    config: &Value,
    registry: &str,
    allow_helpers: bool,
) -> Option<String> {
    let keys = registry_lookup_keys(registry);

    if allow_helpers && let Some(helpers) = config.get("credHelpers").and_then(Value::as_object) {
        for key in &keys {
            if let Some(helper) = helpers.get(key).and_then(Value::as_str)
                && let Some(b64) = query_docker_credential_helper(helper, key)
            {
                return Some(b64);
            }
        }
    }

    if let Some(auths) = config.get("auths").and_then(Value::as_object) {
        for key in &keys {
            if let Some(entry) = auths.get(key).and_then(Value::as_object) {
                if let Some(auth_b64) = entry
                    .get("auth")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(auth_b64.to_owned());
                }
                let user = entry.get("username").and_then(Value::as_str).unwrap_or("");
                let pass = entry.get("password").and_then(Value::as_str).unwrap_or("");
                if !user.is_empty() || !pass.is_empty() {
                    return Some(base64_encode(format!("{user}:{pass}").as_bytes()));
                }
            }
        }
    }

    if allow_helpers && let Some(store) = config.get("credsStore").and_then(Value::as_str) {
        for key in &keys {
            if let Some(b64) = query_docker_credential_helper(store, key) {
                return Some(b64);
            }
        }
    }
    None
}

fn load_docker_basic_auth(registry: &str) -> Option<String> {
    let path = docker_config_path()?;
    let bytes = read_regular_file_bounded(&path, MAX_DOCKER_CONFIG_BYTES).ok()?;
    let config: Value = serde_json::from_slice(&bytes).ok()?;
    let b64 = load_docker_basic_auth_from_config(&config, registry, true)?;
    validate_header_token(&b64).ok()?;
    Some(b64)
}

fn escape_curl_config_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn read_stream_bounded<R: Read>(mut reader: R, max_bytes: u64) -> io::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut exceeded = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if (out.len() as u64).saturating_add(n as u64) > max_bytes {
                    exceeded = true;
                    break;
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok((out, exceeded))
}

fn run_curl_capture(
    extra_args: &[String],
    config_stdin: &str,
    max_stdout: u64,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args([
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "5",
        "--max-time",
        "120",
        "--config",
        "-",
    ])
    .args(extra_args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let cfg = config_stdin.as_bytes().to_vec();

    let (out_res, err_bytes) = thread::scope(|s| {
        let in_handle = stdin.map(|mut w| {
            s.spawn(move || {
                let _ = w.write_all(&cfg);
                drop(w);
            })
        });
        let err_handle = s.spawn(move || -> Vec<u8> {
            if let Some(r) = stderr {
                read_stream_bounded(r, 64 * 1024)
                    .map(|(b, _)| b)
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        });
        let out_res = if let Some(r) = stdout {
            read_stream_bounded(r, max_stdout)
        } else {
            Ok((Vec::new(), false))
        };
        if matches!(out_res, Ok((_, true))) {
            let _ = child.kill();
        }
        if let Some(h) = in_handle {
            let _ = h.join();
        }
        let err_b = err_handle.join().unwrap_or_default();
        (out_res, err_b)
    });

    let status = child.wait()?;
    let (out_bytes, exceeded) = out_res?;
    if exceeded {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("HTTP response exceeded {max_stdout} bytes"),
        ));
    }
    if !status.success() {
        return Err(io::Error::other(format!(
            "curl failed ({status}): {}",
            String::from_utf8_lossy(&err_bytes).trim()
        )));
    }
    Ok((out_bytes, err_bytes))
}

fn parse_final_http_response(raw_headers: &str) -> (Option<u16>, Option<String>) {
    let mut status_code = None;
    let mut www_auth = None;
    for line in raw_headers.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("HTTP/") {
            status_code = line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok());
            www_auth = None;
            continue;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("www-authenticate")
        {
            www_auth = Some(v.trim().to_owned());
        }
    }
    (status_code, www_auth)
}

fn fetch_registry_auth(parsed: &OciImageRef) -> io::Result<Option<RegistryAuth>> {
    let ping_url = format!(
        "https://{}/v2/{}/manifests/{}",
        parsed.registry, parsed.repository, parsed.reference
    );
    let config = format!(
        "header = \"{}\"\n",
        escape_curl_config_value(&format!("Accept: {ACCEPT_MANIFEST_HEADERS}"))
    );
    let args = vec![
        "-sS".to_owned(),
        "-D".to_owned(),
        "-".to_owned(),
        "-o".to_owned(),
        "/dev/null".to_owned(),
        "--max-filesize".to_owned(),
        MAX_JSON_BYTES.to_string(),
        "--".to_owned(),
        ping_url,
    ];
    let (header_bytes, _) = run_curl_capture(&args, &config, 256 * 1024)?;
    let headers = String::from_utf8_lossy(&header_bytes);
    let (status_code, auth_header) = parse_final_http_response(&headers);

    // Only forward registry Basic credentials when explicitly challenged with HTTP 401.
    if status_code != Some(401) {
        return Ok(None);
    }
    let basic_auth = load_docker_basic_auth(&parsed.registry);
    let Some(challenge) = auth_header else {
        return Ok(None);
    };
    if challenge.len() >= 5 && challenge[..5].eq_ignore_ascii_case("basic") {
        return Ok(basic_auth.map(RegistryAuth::Basic));
    }
    let Some((realm, service, scope)) = parse_www_authenticate_bearer(&challenge) else {
        return Ok(None);
    };
    let (realm_host, realm_port) = validate_auth_realm_url(&realm)?;
    let pin = resolve_and_pin_realm_host(&realm_host, realm_port)?;

    let mut token_url = realm;
    let mut sep = if token_url.contains('?') { '&' } else { '?' };
    if let Some(svc) = service {
        token_url.push(sep);
        token_url.push_str("service=");
        token_url.push_str(&percent_encode_query_value(&svc));
        sep = '&';
    }
    let scope_val = scope.unwrap_or_else(|| format!("repository:{}:pull", parsed.repository));
    token_url.push(sep);
    token_url.push_str("scope=");
    token_url.push_str(&percent_encode_query_value(&scope_val));

    let mut tok_cfg = String::new();
    if let Some(ref b64) = basic_auth {
        validate_header_token(b64)?;
        tok_cfg.push_str(&format!(
            "header = \"Authorization: Basic {}\"\n",
            escape_curl_config_value(b64)
        ));
    }
    let mut tok_args = vec![
        "-fsSL".to_owned(),
        "--max-filesize".to_owned(),
        MAX_JSON_BYTES.to_string(),
    ];
    if let Some(p) = pin {
        tok_args.push("--resolve".to_owned());
        tok_args.push(p);
    }
    tok_args.push("--".to_owned());
    tok_args.push(token_url);
    let (tok_stdout, _) = run_curl_capture(&tok_args, &tok_cfg, MAX_JSON_BYTES)?;
    let body: Value = serde_json::from_slice(&tok_stdout)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let token = body
        .get("token")
        .or_else(|| body.get("access_token"))
        .and_then(Value::as_str);
    match token {
        Some(t) => {
            validate_header_token(t)?;
            Ok(Some(RegistryAuth::Bearer(t.to_owned())))
        }
        None => Ok(None),
    }
}

fn fetch_json_bytes_with_auth(
    url: &str,
    auth: Option<&RegistryAuth>,
    max_bytes: u64,
) -> io::Result<Vec<u8>> {
    let mut config = format!(
        "header = \"{}\"\n",
        escape_curl_config_value(&format!("Accept: {ACCEPT_MANIFEST_HEADERS}"))
    );
    if let Some(a) = auth {
        let hv = a.header_value();
        validate_header_token(&hv)?;
        config.push_str(&format!("header = \"{}\"\n", escape_curl_config_value(&hv)));
    }
    let args = vec![
        "-fsSL".to_owned(),
        "--max-filesize".to_owned(),
        max_bytes.to_string(),
        "--".to_owned(),
        url.to_owned(),
    ];
    let (stdout, _) = run_curl_capture(&args, &config, max_bytes)?;
    Ok(stdout)
}

fn resolve_oci_cache_dir(store: Option<&Store>, fallback_dir: &Path) -> (PathBuf, bool) {
    if let Some(st) = store {
        let dir = st.oci_cache_dir();
        let ok = match fs::symlink_metadata(&dir) {
            Ok(meta) => meta.file_type().is_dir(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(parent) = dir.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                DirBuilder::new().mode(0o700).create(&dir).is_ok()
            }
            Err(_) => false,
        };
        if ok {
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            return (dir, true);
        }
    }
    (fallback_dir.to_path_buf(), false)
}

/// Returns the content-addressed cache file path for a verified `sha256:<hex>` OCI layer.
pub fn cached_blob_path(cache_dir: &Path, digest: &str) -> io::Result<PathBuf> {
    let hex = validate_sha256_digest(digest)?;
    Ok(cache_dir.join(format!("{hex}.blob")))
}

fn ensure_cached_blob(
    cache_dir: &Path,
    url: &str,
    auth: Option<&RegistryAuth>,
    digest: &str,
    expected_size: u64,
) -> io::Result<(PathBuf, bool)> {
    let hex = validate_sha256_digest(digest)?;
    let final_path = cache_dir.join(format!("{hex}.blob"));
    match fs::symlink_metadata(&final_path) {
        Ok(meta) if meta.file_type().is_file() => {
            let size_ok = expected_size == 0 || meta.len() == expected_size;
            if size_ok && verify_blob_digest_nofollow(&final_path, digest).is_ok() {
                return Ok((final_path, true));
            }
            let _ = fs::remove_file(&final_path);
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "refusing symlink or non-regular cache entry {}",
                    final_path.display()
                ),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut attempt = 0u32;
    let (tmp_path, mut tmp_file) = loop {
        let nonce = next_temp_nonce();
        let candidate =
            cache_dir.join(format!(".{hex}.tmp-{}-{nanos}-{nonce}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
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

    let limit = if expected_size > 0 {
        expected_size.min(MAX_LAYER_BLOB_BYTES)
    } else {
        MAX_LAYER_BLOB_BYTES
    };
    let dl_res = download_blob_streaming(url, auth, &mut tmp_file, digest, expected_size, limit)
        .and_then(|()| tmp_file.sync_all());
    drop(tmp_file);
    if let Err(err) = dl_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs::rename(&tmp_path, &final_path)?;
    Ok((final_path, false))
}

fn verify_blob_digest_nofollow(blob_path: &Path, digest: &str) -> io::Result<()> {
    let expected = validate_sha256_digest(digest)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(blob_path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular file", blob_path.display()),
        ));
    }
    let actual = cowsh_vmm::sha256::sha256_reader_hex(&mut file)?;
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

fn download_blob_streaming(
    url: &str,
    auth: Option<&RegistryAuth>,
    dest: &mut File,
    digest: &str,
    expected_size: u64,
    max_bytes: u64,
) -> io::Result<()> {
    let expected_hex = validate_sha256_digest(digest)?;
    let mut config = String::new();
    if let Some(a) = auth {
        let hv = a.header_value();
        validate_header_token(&hv)?;
        config.push_str(&format!("header = \"{}\"\n", escape_curl_config_value(&hv)));
    }
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "5",
        "--max-time",
        "120",
        "--max-filesize",
        &max_bytes.to_string(),
        "--config",
        "-",
        "--",
        url,
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let cfg = config.into_bytes();

    let (stream_res, err_bytes) = thread::scope(|s| {
        let in_handle = stdin.map(|mut w| {
            s.spawn(move || {
                let _ = w.write_all(&cfg);
                drop(w);
            })
        });
        let err_handle = s.spawn(move || -> Vec<u8> {
            if let Some(r) = stderr {
                read_stream_bounded(r, 64 * 1024)
                    .map(|(b, _)| b)
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        });
        let stream_res = (|| -> io::Result<(u64, String)> {
            let mut hasher = Sha256::new();
            let mut total = 0u64;
            if let Some(mut out) = stdout {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = match out.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    };
                    total = total.checked_add(n as u64).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "layer size overflow")
                    })?;
                    if total > max_bytes {
                        let _ = child.kill();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("OCI layer blob {digest} exceeded {max_bytes} bytes"),
                        ));
                    }
                    hasher.update(&buf[..n]);
                    dest.write_all(&buf[..n])?;
                }
            }
            Ok((total, hasher.finalize_hex()))
        })();
        if let Some(h) = in_handle {
            let _ = h.join();
        }
        let err_b = err_handle.join().unwrap_or_default();
        (stream_res, err_b)
    });

    let status = child.wait()?;
    let (total_bytes, actual_hex) = stream_res?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "failed to download OCI layer blob {url}: {}",
            String::from_utf8_lossy(&err_bytes).trim()
        )));
    }
    if expected_size > 0 && total_bytes != expected_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "OCI layer blob {digest} size mismatch: expected {expected_size}, got {total_bytes}"
            ),
        ));
    }
    if !actual_hex.eq_ignore_ascii_case(expected_hex) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("OCI layer digest mismatch for {digest}: got sha256:{actual_hex}"),
        ));
    }
    Ok(())
}

fn decompress_to_verified_tar(layer_tar: &Path, verified_tar: &Path) -> io::Result<()> {
    let mut src = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(layer_tar)?;
    let meta = src.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("OCI layer {} is not a regular file", layer_tar.display()),
        ));
    }
    let mut magic = [0u8; 4];
    let n = src.read(&mut magic)?;
    src.seek(SeekFrom::Start(0))?;

    let mut dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(verified_tar)?;

    let copy_capped = |reader: &mut dyn Read, writer: &mut File| -> io::Result<bool> {
        let mut total = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let read_n = match reader.read(&mut buf) {
                Ok(0) => return Ok(false),
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            total = total.checked_add(read_n as u64).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "decompressed size overflow")
            })?;
            if total > MAX_LAYER_DECOMPRESSED_BYTES {
                return Ok(true);
            }
            writer.write_all(&buf[..read_n])?;
        }
    };

    let decompressor: Option<(&str, &[&str])> = if n >= 2 && magic[0] == 0x1f && magic[1] == 0x8b {
        Some(("/usr/bin/gzip", &["-dc"]))
    } else if n >= 4 && magic == [0x28, 0xb5, 0x2f, 0xfd] {
        if Path::new("/opt/homebrew/bin/zstd").is_file() {
            Some(("/opt/homebrew/bin/zstd", &["-dc"]))
        } else if Path::new("/usr/local/bin/zstd").is_file() {
            Some(("/usr/local/bin/zstd", &["-dc"]))
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "zstd OCI layer requires zstd installed at /opt/homebrew/bin/zstd or /usr/local/bin/zstd",
            ));
        }
    } else {
        None
    };

    if let Some((bin, args)) = decompressor {
        let mut child = Command::new(bin)
            .args(args)
            .stdin(Stdio::from(src))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (copy_res, err_bytes) = thread::scope(|s| {
            let err_handle = s.spawn(move || -> Vec<u8> {
                if let Some(r) = stderr {
                    read_stream_bounded(r, 64 * 1024)
                        .map(|(b, _)| b)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            });
            let copy_res = if let Some(mut out) = stdout {
                copy_capped(&mut out, &mut dst)
            } else {
                Ok(false)
            };
            if matches!(copy_res, Ok(true)) {
                let _ = child.kill();
            }
            let err_b = err_handle.join().unwrap_or_default();
            (copy_res, err_b)
        });
        let status = child.wait()?;
        let exceeded = copy_res?;
        if exceeded {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "OCI layer {} exceeds decompressed cap ({MAX_LAYER_DECOMPRESSED_BYTES} bytes)",
                    layer_tar.display()
                ),
            ));
        }
        if !status.success() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "failed decompressing OCI layer {}: {}",
                    layer_tar.display(),
                    String::from_utf8_lossy(&err_bytes).trim()
                ),
            ));
        }
    } else if copy_capped(&mut src, &mut dst)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "OCI layer {} exceeds decompressed cap ({MAX_LAYER_DECOMPRESSED_BYTES} bytes)",
                layer_tar.display()
            ),
        ));
    }
    dst.sync_all()?;
    Ok(())
}

fn parse_tar_octal(field: &[u8]) -> io::Result<u64> {
    if field.first().copied() == Some(0x80) {
        let mut val = 0u64;
        for &b in &field[1..] {
            val = val
                .checked_shl(8)
                .and_then(|v| v.checked_add(u64::from(b)))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "tar size overflow"))?;
        }
        return Ok(val);
    }
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let s = std::str::from_utf8(&field[..end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 tar number"))?
        .trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid tar octal `{s}`"),
        )
    })
}

fn verify_tar_header_checksum(hdr: &[u8; 512]) -> bool {
    let Ok(expected) = parse_tar_octal(&hdr[148..156]) else {
        return false;
    };
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (i, &b) in hdr.iter().enumerate() {
        let byte = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += u64::from(byte);
        signed_sum += i64::from(byte as i8);
    }
    expected == unsigned_sum || (signed_sum >= 0 && expected == signed_sum as u64)
}

fn tar_cstr(field: &[u8]) -> io::Result<String> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end])
        .map(str::to_owned)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 tar header string"))
}

fn parse_pax_records(data: &[u8]) -> io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off < data.len() {
        let rem = &data[off..];
        let Some(sp) = rem.iter().position(|&b| b == b' ') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed PAX header",
            ));
        };
        let len_str = std::str::from_utf8(&rem[..sp])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid PAX length"))?;
        let rec_len: usize = len_str
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid PAX length"))?;
        if rec_len <= sp + 2 || rec_len > rem.len() || rem[rec_len - 1] != b'\n' {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated PAX record",
            ));
        }
        let body = std::str::from_utf8(&rem[sp + 1..rec_len - 1])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 PAX record"))?;
        let Some((k, v)) = body.split_once('=') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PAX record missing '='",
            ));
        };
        out.push((k.to_owned(), v.to_owned()));
        off += rec_len;
    }
    Ok(out)
}

fn normalize_tar_entry_path(raw: &str, allow_dot_dir: bool) -> io::Result<String> {
    if raw.is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsafe tar entry path `{raw}`"),
        ));
    }
    if raw.starts_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing absolute tar entry path `{raw}`"),
        ));
    }
    let mut s = raw;
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped;
    }
    s = s.trim_end_matches('/');
    if s.is_empty() || s == "." {
        if allow_dot_dir {
            return Ok(".".to_owned());
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing empty/dot tar entry path `{raw}`"),
        ));
    }
    let mut parts = Vec::new();
    for comp in Path::new(s).components() {
        match comp {
            Component::Normal(seg) => {
                let seg_str = seg.to_str().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 tar path segment")
                })?;
                parts.push(seg_str);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("refusing traversal tar entry path `{raw}`"),
                ));
            }
        }
    }
    if parts.is_empty() {
        if allow_dot_dir {
            return Ok(".".to_owned());
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing empty tar entry path `{raw}`"),
        ));
    }
    Ok(parts.join("/"))
}

fn symlink_escapes_rootfs(norm_link_path: &str, target: &str) -> bool {
    if target.starts_with('/') {
        return true;
    }
    let mut depth: isize = norm_link_path
        .rsplit_once('/')
        .map(|(parent, _)| parent.split('/').count() as isize)
        .unwrap_or(0);
    for comp in Path::new(target).components() {
        match comp {
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

fn validate_and_collect_whiteouts(verified_tar: &Path) -> io::Result<Vec<String>> {
    let mut file = File::open(verified_tar)?;
    let mut hdr = [0u8; 512];
    let mut entries = 0usize;
    let mut total_payload = 0u64;
    let mut gnu_long_name: Option<String> = None;
    let mut gnu_long_link: Option<String> = None;
    let mut pax_path: Option<String> = None;
    let mut pax_linkpath: Option<String> = None;
    let mut pax_size: Option<u64> = None;
    let mut whiteouts = Vec::new();
    let mut external_symlinks: HashSet<String> = HashSet::new();

    let read_exact_or_eof = |f: &mut File, buf: &mut [u8]| -> io::Result<bool> {
        let mut off = 0usize;
        while off < buf.len() {
            match f.read(&mut buf[off..]) {
                Ok(0) => {
                    if off == 0 {
                        return Ok(false);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "truncated tar archive header",
                    ));
                }
                Ok(n) => off += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    };

    while read_exact_or_eof(&mut file, &mut hdr)? {
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        if !verify_tar_header_checksum(&hdr) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid tar header checksum",
            ));
        }
        let typeflag = hdr[156];
        let hdr_size = parse_tar_octal(&hdr[124..136])?;
        let size = pax_size.take().unwrap_or(hdr_size);
        let padded = size
            .checked_add((512 - (size % 512)) % 512)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "tar entry size overflow"))?;

        match typeflag {
            b'L' | b'K' | b'x' | b'g' => {
                if size > MAX_TAR_META_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "tar metadata entry exceeds cap",
                    ));
                }
                let mut meta_buf = vec![0u8; size as usize];
                file.read_exact(&mut meta_buf)?;
                let skip = padded - size;
                if skip > 0 {
                    file.seek(SeekFrom::Current(skip as i64))?;
                }
                match typeflag {
                    b'L' => {
                        let s = tar_cstr(&meta_buf)?;
                        gnu_long_name = Some(s);
                    }
                    b'K' => {
                        let s = tar_cstr(&meta_buf)?;
                        gnu_long_link = Some(s);
                    }
                    b'x' => {
                        for (k, v) in parse_pax_records(&meta_buf)? {
                            match k.as_str() {
                                "path" => pax_path = Some(v),
                                "linkpath" => pax_linkpath = Some(v),
                                "size" => {
                                    let parsed_sz = v.parse::<u64>().map_err(|_| {
                                        io::Error::new(
                                            io::ErrorKind::InvalidData,
                                            "invalid PAX size",
                                        )
                                    })?;
                                    pax_size = Some(parsed_sz);
                                }
                                _ => {}
                            }
                        }
                    }
                    b'g' => {
                        let _ = parse_pax_records(&meta_buf)?;
                    }
                    _ => unreachable!(),
                }
                continue;
            }
            _ => {}
        }

        entries += 1;
        if entries > MAX_LAYER_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("OCI layer exceeds maximum entry count ({MAX_LAYER_ENTRIES})"),
            ));
        }
        total_payload = total_payload
            .checked_add(size)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "tar total size overflow"))?;
        if total_payload > MAX_LAYER_DECOMPRESSED_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "OCI layer payload exceeds decompressed byte limit",
            ));
        }

        let raw_name = pax_path
            .take()
            .or_else(|| gnu_long_name.take())
            .map_or_else(
                || {
                    let name = tar_cstr(&hdr[0..100])?;
                    let prefix = if &hdr[257..263] == b"ustar\0" || &hdr[257..262] == b"ustar" {
                        tar_cstr(&hdr[345..500])?
                    } else {
                        String::new()
                    };
                    if prefix.is_empty() {
                        Ok::<String, io::Error>(name)
                    } else {
                        Ok(format!("{prefix}/{name}"))
                    }
                },
                Ok,
            )?;
        let raw_link = pax_linkpath
            .take()
            .or_else(|| gnu_long_link.take())
            .map_or_else(|| tar_cstr(&hdr[157..257]), Ok)?;

        let allow_dot = typeflag == b'5';
        let norm_path = normalize_tar_entry_path(&raw_name, allow_dot)?;

        // Reject any entry whose ancestor directory is a previously seen external symlink.
        if norm_path != "." {
            let mut cur = norm_path.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if external_symlinks.contains(parent) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "refusing tar entry `{norm_path}` traversing external symlink `{parent}`"
                        ),
                    ));
                }
                cur = parent;
            }
        }

        match typeflag {
            b'0' | 0 | b'5' => {}
            b'1' => {
                // Hardlinks must stay strictly inside rootfs (no leading `/`, no `..`).
                let _ = normalize_tar_entry_path(&raw_link, false)?;
            }
            b'2' => {
                if raw_link.contains('\0') || raw_link.chars().any(char::is_control) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unsafe symlink target for `{norm_path}`"),
                    ));
                }
                if symlink_escapes_rootfs(&norm_path, &raw_link) {
                    external_symlinks.insert(norm_path.clone());
                }
            }
            b'3' | b'4' => {
                // Standard distro layers may include /dev/* nodes, which tar --exclude=dev/* skips.
                if !norm_path.starts_with("dev/") {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("refusing device node `{norm_path}` in OCI layer"),
                    ));
                }
            }
            b'6' => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("refusing FIFO `{norm_path}` in OCI layer"),
                ));
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("refusing unsupported tar entry type {other:#x} for `{norm_path}`"),
                ));
            }
        }

        if let Some(fname) = Path::new(&norm_path).file_name().and_then(|s| s.to_str())
            && fname.starts_with(".wh.")
        {
            whiteouts.push(norm_path);
        }

        if padded > 0 {
            file.seek(SeekFrom::Current(padded as i64))?;
        }
    }
    Ok(whiteouts)
}

/// Applies OCI whiteout markers (`.wh.<name>` and `.wh..wh..opq`) from `layer_tar` to `rootfs_dir`
/// and extracts the layer contents safely without requiring root privileges.
pub fn apply_oci_whiteouts_and_extract_layer(
    layer_tar: &Path,
    rootfs_dir: &Path,
) -> io::Result<()> {
    let verify_dir = create_private_temp_dir("oci-layer")?;
    let _verify_guard = WorkDirGuard(verify_dir.clone());
    let verified_tar = verify_dir.join("verified.tar");
    decompress_to_verified_tar(layer_tar, &verified_tar)?;

    let whiteouts = validate_and_collect_whiteouts(&verified_tar)?;
    apply_whiteout_paths(whiteouts.iter().map(String::as_str), rootfs_dir)?;

    let extract_out = Command::new("/usr/bin/tar")
        .arg("-xf")
        .arg(&verified_tar)
        .arg("-C")
        .arg(rootfs_dir)
        .args([
            "--no-same-owner",
            "--no-same-permissions",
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
        if raw.is_empty() {
            continue;
        }
        let trimmed = raw.trim();
        if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe control character in OCI whiteout path `{raw}`"),
            ));
        }
        let mut norm = trimmed;
        while let Some(stripped) = norm.strip_prefix("./") {
            norm = stripped;
        }
        norm = norm.trim_end_matches('/');
        if norm.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe empty OCI whiteout path `{raw}`"),
            ));
        }
        let path = Path::new(norm);
        if path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe OCI whiteout path `{raw}`"),
            ));
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid OCI whiteout file name in `{raw}`"),
            ));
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
            if victim.is_empty()
                || victim == "."
                || victim == ".."
                || victim.contains('/')
                || victim.starts_with(".wh.")
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("refusing unsafe OCI whiteout entry `{raw}`"),
                ));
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

fn open_dir_nofollow(
    parent_fd: i32,
    name: &str,
    create_mode: Option<u32>,
) -> io::Result<Option<OwnedFd>> {
    let name_c = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid directory name"))?;
    if let Some(mode) = create_mode {
        let rc = unsafe { libc::mkdirat(parent_fd, name_c.as_ptr(), mode as libc::mode_t) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
    }
    let fd = unsafe {
        libc::openat(
            parent_fd,
            name_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT) if create_mode.is_none() => Ok(None),
            Some(libc::ELOOP) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("refusing symlink directory `{name}` in OCI rootfs"),
            )),
            Some(libc::ENOTDIR) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected directory `{name}` in OCI rootfs"),
            )),
            _ => Err(err),
        };
    }
    Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn open_file_nofollow_at(
    dir_fd: i32,
    name: &str,
    flags: libc::c_int,
    mode: u32,
) -> io::Result<File> {
    let name_c = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))?;
    let fd = unsafe {
        libc::openat(
            dir_fd,
            name_c.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("refusing symlink file `{name}` in OCI rootfs"),
            ));
        }
        return Err(err);
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected regular file `{name}` in OCI rootfs"),
        ));
    }
    Ok(file)
}

/// Applies small distro-compatibility fixes to an extracted OCI rootfs before packing into ext4.
pub fn prepare_distro_rootfs(rootfs_dir: &Path) -> io::Result<()> {
    let root_c = CString::new(rootfs_dir.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid rootfs path"))?;
    let root_fd = unsafe {
        libc::open(
            root_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let root_owned = unsafe { OwnedFd::from_raw_fd(root_fd) };

    if let Some(etc_fd) = open_dir_nofollow(root_owned.as_raw_fd(), "etc", None)? {
        // Debian/Ubuntu `apt` drops privileges to `_apt` by default, which can fail when tar
        // layers were unpacked unprivileged on macOS.
        if let Some(apt_fd) = open_dir_nofollow(etc_fd.as_raw_fd(), "apt", None)? {
            let conf_d_fd = open_dir_nofollow(apt_fd.as_raw_fd(), "apt.conf.d", Some(0o755))?
                .ok_or_else(|| io::Error::other("failed opening etc/apt/apt.conf.d"))?;
            let mut conf_file = open_file_nofollow_at(
                conf_d_fd.as_raw_fd(),
                "99cowsh",
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
                0o644,
            )?;
            conf_file.write_all(
                concat!(
                    "APT::Sandbox::User \"root\";\n",
                    "APT::Install-Recommends \"false\";\n",
                    "APT::Install-Suggests \"false\";\n",
                    "Dpkg::Options {\n",
                    "    \"--force-confdef\";\n",
                    "    \"--force-confold\";\n",
                    "};\n",
                )
                .as_bytes(),
            )?;
        }

        // Ensure `/etc/hosts` resolves localhost and cowsh even offline.
        ensure_hosts_contains_cowsh_at(etc_fd.as_raw_fd())?;
    }

    // Ensure `/tmp` (sticky 01777) and `/root` exist without following symlinks.
    let tmp_fd = open_dir_nofollow(root_owned.as_raw_fd(), "tmp", Some(0o1777))?
        .ok_or_else(|| io::Error::other("failed opening tmp"))?;
    let _ = unsafe { libc::fchmod(tmp_fd.as_raw_fd(), 0o1777) };
    let _ = open_dir_nofollow(root_owned.as_raw_fd(), "root", Some(0o700))?;
    Ok(())
}

fn ensure_hosts_contains_cowsh_at(etc_fd: i32) -> io::Result<()> {
    let mut hosts = open_file_nofollow_at(etc_fd, "hosts", libc::O_RDWR | libc::O_CREAT, 0o644)?;
    let mut existing = Vec::new();
    Read::by_ref(&mut hosts)
        .take(MAX_HOSTS_BYTES.saturating_add(1))
        .read_to_end(&mut existing)?;
    if existing.len() as u64 > MAX_HOSTS_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "etc/hosts exceeds maximum allowed size",
        ));
    }
    if existing.is_empty() {
        hosts.set_len(0)?;
        hosts.seek(SeekFrom::Start(0))?;
        return hosts.write_all(b"127.0.0.1 localhost cowsh\n::1 localhost\n");
    }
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
    hosts.seek(SeekFrom::End(0))?;
    if !existing.ends_with(b"\n") {
        hosts.write_all(b"\n")?;
    }
    hosts.write_all(b"127.0.0.1 cowsh\n")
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
        assert!(lookup_distro_preset("kali").is_some());
        assert!(lookup_distro_preset("void").is_some());
        assert!(lookup_distro_preset("alma").is_some());
        assert!(lookup_distro_preset("centos").is_some());
        assert!(lookup_distro_preset("amazon").is_some());
        assert!(lookup_distro_preset("oracle").is_some());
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

    #[test]
    fn cached_blob_path_validates_digest_and_reuses_verified_cache_entry() {
        let cache_dir =
            std::env::temp_dir().join(format!("cowsh-oci-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache_dir);
        fs::create_dir_all(&cache_dir).unwrap();

        let digest = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let blob_path = cached_blob_path(&cache_dir, digest).unwrap();
        assert_eq!(
            blob_path,
            cache_dir.join("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad.blob")
        );
        assert!(cached_blob_path(&cache_dir, "sha256:invalid").is_err());

        fs::write(&blob_path, b"abc").unwrap();
        let (resolved, was_cached) = ensure_cached_blob(&cache_dir, "", None, digest, 0).unwrap();
        assert!(was_cached);
        assert_eq!(resolved, blob_path);

        let _ = fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn whiteout_rejects_dot_and_malformed_markers() {
        let base = create_private_temp_dir("oci-wh-dot").unwrap();
        let _guard = WorkDirGuard(base.clone());
        let root = base.join("rootfs");
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/keep.conf"), b"ok").unwrap();

        assert!(apply_whiteout_paths(["etc/.wh.."].into_iter(), &root).is_err());
        assert!(apply_whiteout_paths([".wh.."].into_iter(), &root).is_err());
        assert!(apply_whiteout_paths(["etc/.wh..."].into_iter(), &root).is_err());
        assert!(apply_whiteout_paths(["etc/.wh..wh.aufs"].into_iter(), &root).is_err());
        assert!(apply_whiteout_paths(["../etc/.wh.keep.conf"].into_iter(), &root).is_err());
        assert!(root.join("etc/keep.conf").exists());
    }

    #[test]
    fn prepare_distro_rootfs_rejects_symlinks() {
        let base = create_private_temp_dir("oci-prep-sym").unwrap();
        let _guard = WorkDirGuard(base.clone());
        let root = base.join("rootfs");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("etc")).unwrap();
        assert!(prepare_distro_rootfs(&root).is_err());
        assert!(!outside.join("hosts").exists());
    }

    #[test]
    fn validates_oci_refs_bearer_escapes_and_realm_ips() {
        assert!(parse_image_ref("ghcr.io/a/%2e%2e/b:latest").is_err());
        assert!(parse_image_ref("ghcr.io/a/b:latest?x=1").is_err());
        assert!(parse_image_ref("ghcr.io/a/b:latest#frag").is_err());

        let escaped = r#"Bearer realm="https://auth.example.com/tok",service="a\"b\\c",scope="repository:org/app:pull""#;
        let (realm, svc, scope) = parse_www_authenticate_bearer(escaped).unwrap();
        assert_eq!(realm, "https://auth.example.com/tok");
        assert_eq!(svc.as_deref(), Some("a\"b\\c"));
        assert_eq!(scope.as_deref(), Some("repository:org/app:pull"));
        assert_eq!(
            percent_encode_query_value("a b:c/d&e=f"),
            "a%20b%3Ac%2Fd%26e%3Df"
        );

        assert!(validate_auth_realm_url("https://127.0.0.1/token").is_err());
        assert!(validate_auth_realm_url("https://10.0.0.5/token").is_err());
        assert!(validate_auth_realm_url("https://169.254.169.254/latest").is_err());
        assert!(validate_auth_realm_url("https://[::1]/token").is_err());
        assert!(validate_auth_realm_url("https://[::ffff:127.0.0.1]/token").is_err());
        assert!(validate_auth_realm_url("https://user:pass@auth.example.com/token").is_err());
        assert!(validate_auth_realm_url("https://localhost/token").is_err());
        assert!(validate_auth_realm_url("https://auth.docker.io/token").is_ok());
    }

    fn push_tar_entry(out: &mut Vec<u8>, name: &str, typeflag: u8, linkname: &str, data: &[u8]) {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        hdr[..nb.len()].copy_from_slice(nb);
        hdr[100..108].copy_from_slice(b"0000644\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let sz = format!("{:011o}\0", data.len());
        hdr[124..136].copy_from_slice(sz.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = typeflag;
        let lb = linkname.as_bytes();
        hdr[157..157 + lb.len()].copy_from_slice(lb);
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let cksum: u64 = hdr.iter().map(|&b| u64::from(b)).sum();
        let ck = format!("{cksum:06o}\0 ");
        hdr[148..156].copy_from_slice(ck.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.resize(out.len() + pad, 0);
    }

    #[test]
    fn tar_validator_rejects_fifo_device_traversal_and_symlink_escape() {
        let base = create_private_temp_dir("oci-tar-val").unwrap();
        let _guard = WorkDirGuard(base.clone());
        let check =
            |label: &str, name: &str, tf: u8, link: &str, extra: Option<(&str, u8, &str)>| {
                let mut tar = Vec::new();
                push_tar_entry(&mut tar, name, tf, link, b"");
                if let Some((n2, t2, l2)) = extra {
                    push_tar_entry(&mut tar, n2, t2, l2, b"x");
                }
                tar.resize(tar.len() + 1024, 0);
                let p = base.join(format!("{label}.tar"));
                fs::write(&p, &tar).unwrap();
                validate_and_collect_whiteouts(&p)
            };

        assert!(check("fifo", "tmp/pipe", b'6', "", None).is_err());
        assert!(check("dev", "etc/null", b'3', "", None).is_err());
        assert!(check("dev_ok", "dev/null", b'3', "", None).is_ok());
        assert!(check("abs", "/etc/passwd", b'0', "", None).is_err());
        assert!(check("dotdot", "a/../b", b'0', "", None).is_err());
        assert!(check("nl", "etc/a\nb", b'0', "", None).is_err());
        assert!(check("hardlink_esc", "etc/hl", b'1', "../secret", None).is_err());
        assert!(
            check(
                "sym_esc",
                "etc/s",
                b'2',
                "/outside",
                Some(("etc/s/pwn", b'0', ""))
            )
            .is_err()
        );
    }

    #[test]
    fn loads_docker_config_basic_auth_and_encodes_base64() {
        assert_eq!(base64_encode(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64_encode(b"a"), "YQ==");
        assert_eq!(base64_encode(b"ab"), "YWI=");
        assert_eq!(base64_encode(b"abc"), "YWJj");

        let cfg = serde_json::json!({
            "auths": {
                "ghcr.io": { "auth": "dXNlcjpwYXNz" },
                "index.docker.io": { "username": "alice", "password": "s3cr3t" }
            }
        });
        assert_eq!(
            load_docker_basic_auth_from_config(&cfg, "ghcr.io", false).as_deref(),
            Some("dXNlcjpwYXNz")
        );
        assert_eq!(
            load_docker_basic_auth_from_config(&cfg, DOCKER_HUB_REGISTRY, false).as_deref(),
            Some(base64_encode(b"alice:s3cr3t").as_str())
        );
        assert_eq!(
            load_docker_basic_auth_from_config(&cfg, "quay.io", false),
            None
        );
    }
}
