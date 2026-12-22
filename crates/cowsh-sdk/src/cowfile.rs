use std::collections::HashMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use cowsh_vmm::sha256::Sha256;

use crate::matrix::{MatrixCopySpec, pack_copy_archive, shell_single_quote};
use crate::oci;
use crate::store::{
    Store, next_temp_nonce, read_regular_file_bounded, validate_name, write_file_atomic_nofollow,
};

const MAX_COWFILE_BYTES: u64 = 1024 * 1024;
const MAX_IGNORE_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SIDECAR_BYTES: u64 = 1024 * 1024;
const MAX_WALK_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildStep {
    Env {
        key: String,
        value: String,
    },
    Workdir(String),
    Copy {
        src: String,
        dst: String,
    },
    CopyFromStage {
        stage: String,
        src: String,
        dst: String,
    },
    Run(String),
}

/// One `FROM ... [AS <alias>]` build stage inside a `Cowfile` or `Dockerfile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CowfileStage {
    pub alias: Option<String>,
    pub from: String,
    pub steps: Vec<BuildStep>,
}

impl CowfileStage {
    /// Returns whether this stage requires a warm-freeze setup session (`COPY` or `RUN` steps).
    pub fn needs_warm_setup(&self) -> bool {
        self.steps.iter().any(|s| {
            matches!(
                s,
                BuildStep::Copy { .. } | BuildStep::CopyFromStage { .. } | BuildStep::Run(_)
            )
        })
    }

    /// Resolves whether networking should be enabled during this stage's `RUN` steps.
    pub fn effective_net(&self, explicit_net: Option<bool>) -> bool {
        if let Some(explicit) = explicit_net {
            explicit
        } else {
            self.steps.iter().any(|s| matches!(s, BuildStep::Run(_)))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cowfile {
    pub name: Option<String>,
    pub from: String,
    pub memory_mb: Option<usize>,
    pub cpus: Option<u32>,
    pub disk_size_mb: Option<u64>,
    pub net: Option<bool>,
    pub matrix: Vec<String>,
    pub stages: Vec<CowfileStage>,
    pub steps: Vec<BuildStep>,
    pub cmd: Option<String>,
    pub entrypoint: Option<String>,
    pub labels: Vec<(String, String)>,
}

/// Runtime defaults persisted from a `Cowfile` or `Dockerfile` build (`ENV`, `WORKDIR`, `CMD`, `ENTRYPOINT`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CowfileRuntime {
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub cmd: Option<String>,
    #[serde(default)]
    pub entrypoint: Option<String>,
}

impl CowfileRuntime {
    /// Returns `true` when no runtime defaults are configured.
    pub fn is_empty(&self) -> bool {
        self.env.is_empty()
            && self.workdir.is_none()
            && self.cmd.is_none()
            && self.entrypoint.is_none()
    }

    /// Merges persisted `ENV` pairs into `base_env` (`KEY=VALUE`), replacing existing keys in place.
    pub fn merge_env(&self, base_env: &mut Vec<String>) {
        for (key, value) in &self.env {
            let prefix = format!("{key}=");
            let entry = format!("{key}={value}");
            if let Some(slot) = base_env.iter_mut().find(|e| e.starts_with(&prefix)) {
                *slot = entry;
            } else {
                base_env.push(entry);
            }
        }
    }

    /// Wraps a non-interactive shell command with `cd <workdir> && ...` when a non-root `WORKDIR` is set.
    pub fn wrap_exec_command(&self, cmd: &str) -> String {
        match self.workdir.as_deref() {
            Some(wd) if !wd.is_empty() && wd != "/" => {
                format!("cd {} && {cmd}", shell_single_quote(wd))
            }
            _ => cmd.to_owned(),
        }
    }
}

impl Cowfile {
    /// Parses a `Cowfile` (or `Dockerfile`) from text, applying optional `--build-arg KEY=VAL` overrides.
    pub fn parse(input: &str, build_args: &[(String, String)]) -> io::Result<Self> {
        let mut arg_overrides: HashMap<String, String> = HashMap::new();
        for (k, v) in build_args {
            arg_overrides.insert(k.clone(), v.clone());
        }
        let mut global_args: HashMap<String, String> = HashMap::new();
        let mut stage_args: HashMap<String, String> = HashMap::new();

        let logical_lines = join_continued_lines(input);

        let mut name = None;
        let mut stages: Vec<CowfileStage> = Vec::new();
        let mut current_from: Option<String> = None;
        let mut current_alias: Option<String> = None;
        let mut memory_mb = None;
        let mut cpus = None;
        let mut disk_size_mb = None;
        let mut net = None;
        let mut matrix = Vec::new();
        let mut steps = Vec::new();
        let mut current_workdir = "/".to_owned();
        let mut cmd = None;
        let mut entrypoint = None;
        let mut labels = Vec::new();

        for (line_no, raw_line) in logical_lines {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (kw_raw, rest_raw) = split_instruction(trimmed);
            let kw = kw_raw.to_ascii_uppercase();
            let rest = rest_raw.trim();
            let in_stage = current_from.is_some();

            if !in_stage && !matches!(kw.as_str(), "ARG" | "FROM" | "NAME") {
                return Err(parse_err(
                    line_no,
                    format!("instruction `{kw}` is not allowed before FROM"),
                ));
            }

            match kw.as_str() {
                "ARG" => {
                    if rest.is_empty() {
                        return Err(parse_err(line_no, "ARG requires a variable name"));
                    }
                    let (key, default_raw) = match rest.split_once('=') {
                        Some((k, v)) => (k.trim(), Some(unquote(v.trim()))),
                        None => (rest.trim(), None),
                    };
                    if !is_valid_ident(key) {
                        return Err(parse_err(line_no, format!("invalid ARG name `{key}`")));
                    }
                    if in_stage {
                        let val = if let Some(ov) = arg_overrides.get(key) {
                            ov.clone()
                        } else if let Some(def_raw) = default_raw {
                            expand_vars(&def_raw, &stage_args)
                        } else {
                            global_args.get(key).cloned().unwrap_or_default()
                        };
                        stage_args.insert(key.to_owned(), val);
                    } else {
                        let val = if let Some(ov) = arg_overrides.get(key) {
                            ov.clone()
                        } else if let Some(def_raw) = default_raw {
                            expand_vars(&def_raw, &global_args)
                        } else {
                            String::new()
                        };
                        global_args.insert(key.to_owned(), val);
                    }
                }
                "FROM" => {
                    if let Some(prev_from) = current_from.take() {
                        stages.push(CowfileStage {
                            alias: current_alias.take(),
                            from: prev_from,
                            steps: std::mem::take(&mut steps),
                        });
                        current_workdir = "/".to_owned();
                        cmd = None;
                        entrypoint = None;
                    }
                    let (base_raw, alias_raw) =
                        parse_from_arg(rest).map_err(|msg| parse_err(line_no, msg))?;
                    let base = expand_vars(&base_raw, &global_args);
                    reject_control_or_ws(&base, "FROM base")
                        .map_err(|msg| parse_err(line_no, msg))?;
                    let alias = match alias_raw {
                        Some(a_raw) => {
                            let a = expand_vars(&a_raw, &global_args);
                            validate_stage_alias(&a).map_err(|msg| parse_err(line_no, msg))?;
                            Some(a)
                        }
                        None => None,
                    };
                    if let Some(ref a) = alias
                        && stages.iter().any(|s| {
                            s.alias
                                .as_deref()
                                .is_some_and(|existing| existing.eq_ignore_ascii_case(a))
                        })
                    {
                        return Err(parse_err(
                            line_no,
                            format!("duplicate FROM stage alias `{a}`"),
                        ));
                    }
                    stage_args.clear();
                    current_from = Some(base);
                    current_alias = alias;
                }
                "NAME" => {
                    let active_args = if in_stage { &stage_args } else { &global_args };
                    let snap = expand_vars(&unquote(rest), active_args);
                    reject_control_chars(&snap, "NAME").map_err(|msg| parse_err(line_no, msg))?;
                    validate_name(&snap).map_err(|e| parse_err(line_no, e.to_string()))?;
                    name = Some(snap);
                }
                "MEMORY" => {
                    let val = expand_vars(rest, &stage_args);
                    reject_control_chars(&val, "MEMORY").map_err(|msg| parse_err(line_no, msg))?;
                    let mb = parse_size_mb(&val, 1, 16 * 1024)
                        .map_err(|msg| parse_err(line_no, format!("MEMORY: {msg}")))?;
                    memory_mb = Some(mb as usize);
                }
                "CPUS" => {
                    let val = expand_vars(rest, &stage_args);
                    reject_control_chars(&val, "CPUS").map_err(|msg| parse_err(line_no, msg))?;
                    let n: u32 = val.trim().parse().map_err(|_| {
                        parse_err(line_no, "CPUS must be an integer between 1 and 8")
                    })?;
                    if n == 0 || n > 8 {
                        return Err(parse_err(line_no, "CPUS must be between 1 and 8"));
                    }
                    cpus = Some(n);
                }
                "DISK" => {
                    let val = expand_vars(rest, &stage_args);
                    reject_control_chars(&val, "DISK").map_err(|msg| parse_err(line_no, msg))?;
                    let mb = parse_size_mb(&val, 1, 64 * 1024)
                        .map_err(|msg| parse_err(line_no, format!("DISK: {msg}")))?;
                    disk_size_mb = Some(mb);
                }
                "NET" => {
                    let val = expand_vars(rest, &stage_args);
                    reject_control_chars(&val, "NET").map_err(|msg| parse_err(line_no, msg))?;
                    let v = match val.trim().to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" | "yes" => true,
                        "off" | "false" | "0" | "no" => false,
                        other => {
                            return Err(parse_err(
                                line_no,
                                format!(
                                    "invalid NET value `{other}`; expected on/off or true/false"
                                ),
                            ));
                        }
                    };
                    net = Some(v);
                }
                "MATRIX" => {
                    let val = expand_vars(rest, &stage_args);
                    reject_control_chars(&val, "MATRIX").map_err(|msg| parse_err(line_no, msg))?;
                    for part in val.split([',', ' ', '\t']) {
                        let t = part.trim();
                        if !t.is_empty() {
                            validate_name(t).map_err(|e| parse_err(line_no, e.to_string()))?;
                            if !matrix.iter().any(|existing| existing == t) {
                                matrix.push(t.to_owned());
                            }
                        }
                    }
                }
                "ENV" => {
                    let pairs = parse_env_pairs(rest).map_err(|msg| parse_err(line_no, msg))?;
                    for (key, raw_val) in pairs {
                        let value = expand_vars(&raw_val, &stage_args);
                        if value.contains('\0') {
                            return Err(parse_err(line_no, "ENV value must not contain NUL bytes"));
                        }
                        steps.push(BuildStep::Env { key, value });
                    }
                }
                "WORKDIR" => {
                    let raw_wd = expand_vars(&unquote(rest), &stage_args);
                    if raw_wd.is_empty()
                        || raw_wd.contains('\0')
                        || raw_wd.contains('\n')
                        || raw_wd.contains('\r')
                    {
                        return Err(parse_err(
                            line_no,
                            "WORKDIR requires a valid non-empty path",
                        ));
                    }
                    let joined = if raw_wd.starts_with('/') {
                        raw_wd
                    } else {
                        format!(
                            "{}/{}",
                            current_workdir.trim_end_matches('/'),
                            raw_wd.trim_start_matches('/')
                        )
                    };
                    let resolved = normalize_guest_abs_path(&joined);
                    current_workdir = resolved.clone();
                    steps.push(BuildStep::Workdir(resolved));
                }
                "COPY" => {
                    let (from_stage_raw, src_raw, dst_raw) =
                        parse_copy_args(rest).map_err(|msg| parse_err(line_no, msg))?;
                    let src = expand_vars(&src_raw, &stage_args);
                    let dst_expanded = expand_vars(&dst_raw, &stage_args);
                    reject_control_chars(&src, "COPY source")
                        .map_err(|msg| parse_err(line_no, msg))?;
                    reject_control_chars(&dst_expanded, "COPY destination")
                        .map_err(|msg| parse_err(line_no, msg))?;
                    let dst = resolve_guest_dst(&dst_expanded, &current_workdir);
                    if let Some(stage_ref_raw) = from_stage_raw {
                        let stage_ref = expand_vars(&stage_ref_raw, &stage_args);
                        reject_control_chars(&stage_ref, "COPY --from")
                            .map_err(|msg| parse_err(line_no, msg))?;
                        let resolved_stage = resolve_prior_stage_key(&stages, &stage_ref)
                            .ok_or_else(|| {
                                parse_err(
                                    line_no,
                                    format!(
                                        "COPY --from={stage_ref} does not match any earlier build stage"
                                    ),
                                )
                            })?;
                        steps.push(BuildStep::CopyFromStage {
                            stage: resolved_stage,
                            src,
                            dst,
                        });
                    } else {
                        steps.push(BuildStep::Copy { src, dst });
                    }
                }
                "RUN" => {
                    let cmd_str = parse_run_or_cmd_arg(rest, &stage_args)
                        .map_err(|msg| parse_err(line_no, format!("RUN: {msg}")))?;
                    steps.push(BuildStep::Run(cmd_str));
                }
                "CMD" => {
                    cmd = Some(
                        parse_run_or_cmd_arg(rest, &stage_args)
                            .map_err(|msg| parse_err(line_no, format!("CMD: {msg}")))?,
                    );
                }
                "ENTRYPOINT" => {
                    entrypoint = Some(
                        parse_run_or_cmd_arg(rest, &stage_args)
                            .map_err(|msg| parse_err(line_no, format!("ENTRYPOINT: {msg}")))?,
                    );
                }
                "LABEL" => {
                    if let Ok(pairs) = parse_env_pairs(rest) {
                        for (k, raw_v) in pairs {
                            let v = expand_vars(&raw_v, &stage_args);
                            if !v.contains('\0') {
                                labels.push((k, v));
                            }
                        }
                    }
                }
                // Accepted for Dockerfile drop-in compatibility.
                "EXPOSE" | "USER" | "VOLUME" | "STOPSIGNAL" | "SHELL" | "HEALTHCHECK" => {}
                other => {
                    return Err(parse_err(
                        line_no,
                        format!("unsupported instruction `{other}`"),
                    ));
                }
            }
        }

        let from = current_from.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cowfile is missing a required `FROM <distro|image|snapshot>` instruction",
            )
        })?;
        stages.push(CowfileStage {
            alias: current_alias,
            from: from.clone(),
            steps: steps.clone(),
        });

        Ok(Self {
            name,
            from,
            memory_mb,
            cpus,
            disk_size_mb,
            net,
            matrix,
            stages,
            steps,
            cmd,
            entrypoint,
            labels,
        })
    }

    /// Loads and parses a `Cowfile` (or `Dockerfile`) from disk, rejecting symlinks and oversized files.
    pub fn from_file(path: &Path, build_args: &[(String, String)]) -> io::Result<Self> {
        let bytes = read_regular_file_bounded(path, MAX_COWFILE_BYTES).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("failed to read `{}`: {err}", path.display()),
            )
        })?;
        let text =
            String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Self::parse(&text, build_args)
    }

    /// Returns `true` when the Cowfile defines more than one `FROM` stage.
    pub fn is_multi_stage(&self) -> bool {
        self.stages.len() > 1
    }

    /// Returns whether this Cowfile requires a warm-freeze setup session (`COPY` or `RUN` steps).
    pub fn needs_warm_setup(&self) -> bool {
        self.stages.iter().any(CowfileStage::needs_warm_setup)
    }

    /// Resolves whether networking should be enabled during build `RUN` steps.
    /// Defaults to `true` when there are `RUN` steps (matching `docker build`).
    pub fn effective_net(&self) -> bool {
        if let Some(explicit) = self.net {
            explicit
        } else {
            self.stages
                .iter()
                .any(|st| st.steps.iter().any(|s| matches!(s, BuildStep::Run(_))))
        }
    }

    /// Extracts runtime defaults (`ENV`, `WORKDIR`, `CMD`, `ENTRYPOINT`) to persist alongside the built snapshot.
    pub fn runtime_config(&self) -> CowfileRuntime {
        let mut env: Vec<(String, String)> = Vec::new();
        let mut workdir: Option<String> = None;
        for step in &self.steps {
            match step {
                BuildStep::Env { key, value } => {
                    if let Some((_, existing)) = env.iter_mut().find(|(k, _)| k == key) {
                        *existing = value.clone();
                    } else {
                        env.push((key.clone(), value.clone()));
                    }
                }
                BuildStep::Workdir(wd) => {
                    workdir = Some(wd.clone());
                }
                BuildStep::Copy { .. } | BuildStep::CopyFromStage { .. } | BuildStep::Run(_) => {}
            }
        }
        CowfileRuntime {
            env,
            workdir,
            cmd: self.cmd.clone(),
            entrypoint: self.entrypoint.clone(),
        }
    }

    /// Resolves the target snapshot name from CLI override, `NAME` directive, or context directory name.
    pub fn resolve_target_name(
        &self,
        override_name: Option<&str>,
        context_dir: &Path,
    ) -> io::Result<String> {
        if let Some(name) = override_name {
            validate_name(name)?;
            return Ok(name.to_owned());
        }
        if let Some(ref name) = self.name {
            validate_name(name)?;
            return Ok(name.clone());
        }
        if let Ok(canon) = fs::canonicalize(context_dir)
            && let Some(leaf) = canon.file_name().and_then(|n| n.to_str())
        {
            let sanitized: String = leaf
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                        c
                    } else {
                        '-'
                    }
                })
                .take(64)
                .collect();
            if validate_name(&sanitized).is_ok() {
                return Ok(sanitized);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "could not infer snapshot name; set `NAME <name>` in Cowfile or pass `-t <name>`",
        ))
    }

    /// Computes a deterministic SHA-256 build cache key from the parsed Cowfile and all `COPY` inputs.
    pub fn compute_build_hash(&self, context_dir: &Path) -> io::Result<String> {
        self.compute_build_hash_with_base(context_dir, None)
    }

    /// Computes a deterministic length-prefixed SHA-256 build cache key including an optional base
    /// snapshot/image digest so upstream base updates invalidate cached builds.
    pub fn compute_build_hash_with_base(
        &self,
        context_dir: &Path,
        base_digest: Option<&str>,
    ) -> io::Result<String> {
        let canon_ctx = fs::canonicalize(context_dir)?;
        let ignore = IgnoreMatcher::load(&canon_ctx)?;
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, b"SCHEMA", b"cowfile-v3");
        hash_field(&mut hasher, b"VER", env!("CARGO_PKG_VERSION").as_bytes());
        hash_opt_str(
            &mut hasher,
            b"MEM",
            self.memory_mb.map(|v| v.to_string()).as_deref(),
        );
        hash_opt_str(
            &mut hasher,
            b"CPUS",
            self.cpus.map(|v| v.to_string()).as_deref(),
        );
        hash_opt_str(
            &mut hasher,
            b"DISK",
            self.disk_size_mb.map(|v| v.to_string()).as_deref(),
        );
        hash_field(
            &mut hasher,
            b"NET",
            if self.effective_net() { b"1" } else { b"0" },
        );
        hash_opt_str(&mut hasher, b"BASE_DIGEST", base_digest);
        if let Some(raw_ignore) = ignore.raw_contents() {
            hash_field(&mut hasher, b"IGNORE", raw_ignore.as_bytes());
        }
        hash_u64(&mut hasher, b"LABEL_COUNT", self.labels.len() as u64);
        for (k, v) in &self.labels {
            hash_field(&mut hasher, b"LABEL_K", k.as_bytes());
            hash_field(&mut hasher, b"LABEL_V", v.as_bytes());
        }

        hash_u64(&mut hasher, b"STAGE_COUNT", self.stages.len() as u64);
        for (stage_idx, stage) in self.stages.iter().enumerate() {
            hash_u64(&mut hasher, b"STAGE_IDX", stage_idx as u64);
            hash_opt_str(&mut hasher, b"STAGE_ALIAS", stage.alias.as_deref());
            hash_field(&mut hasher, b"STAGE_FROM", stage.from.as_bytes());
            hash_field(
                &mut hasher,
                b"STAGE_NET",
                if stage.effective_net(self.net) {
                    b"1"
                } else {
                    b"0"
                },
            );
            hash_u64(&mut hasher, b"STEP_COUNT", stage.steps.len() as u64);

            for step in &stage.steps {
                match step {
                    BuildStep::Env { key, value } => {
                        hash_field(&mut hasher, b"STEP", b"ENV");
                        hash_field(&mut hasher, b"K", key.as_bytes());
                        hash_field(&mut hasher, b"V", value.as_bytes());
                    }
                    BuildStep::Workdir(wd) => {
                        hash_field(&mut hasher, b"STEP", b"WORKDIR");
                        hash_field(&mut hasher, b"WD", wd.as_bytes());
                    }
                    BuildStep::Run(cmd) => {
                        hash_field(&mut hasher, b"STEP", b"RUN");
                        hash_field(&mut hasher, b"CMD", cmd.as_bytes());
                    }
                    BuildStep::Copy { src, dst } => {
                        hash_field(&mut hasher, b"STEP", b"COPY");
                        hash_field(&mut hasher, b"SRC", src.as_bytes());
                        hash_field(&mut hasher, b"DST", dst.as_bytes());
                        let host_src = resolve_context_path(&canon_ctx, src)?;
                        hash_path_recursive(
                            &canon_ctx,
                            &host_src,
                            &host_src,
                            &ignore,
                            &mut hasher,
                            0,
                        )?;
                    }
                    BuildStep::CopyFromStage { stage, src, dst } => {
                        hash_field(&mut hasher, b"STEP", b"COPY_FROM");
                        hash_field(&mut hasher, b"STAGE", stage.as_bytes());
                        hash_field(&mut hasher, b"SRC", src.as_bytes());
                        hash_field(&mut hasher, b"DST", dst.as_bytes());
                    }
                }
            }
        }
        hash_opt_str(&mut hasher, b"CMD", self.cmd.as_deref());
        hash_opt_str(&mut hasher, b"ENTRYPOINT", self.entrypoint.as_deref());
        Ok(hasher.finalize_hex())
    }

    /// Builds the guest warm-setup shell script and optional stdin ustar archive for a single-stage Cowfile.
    pub fn compile_warm_setup(&self, context_dir: &Path) -> io::Result<(String, Option<Vec<u8>>)> {
        compile_stage_warm_setup(&self.steps, context_dir, &HashMap::new())
    }
}

/// Builds the guest warm-setup shell script and optional stdin ustar archive for `steps`,
/// resolving `COPY --from=<stage>` payloads against `stage_roots` (extracted stage rootfs dirs).
pub fn compile_stage_warm_setup(
    steps: &[BuildStep],
    context_dir: &Path,
    stage_roots: &HashMap<String, PathBuf>,
) -> io::Result<(String, Option<Vec<u8>>)> {
    let canon_ctx = fs::canonicalize(context_dir)?;
    let ignore = IgnoreMatcher::load(&canon_ctx)?;
    let empty_ignore = IgnoreMatcher::default();

    struct StagedCopy {
        root_dir: PathBuf,
        host_path: PathBuf,
        dst: String,
        apply_ignore: bool,
    }

    let mut copy_steps: Vec<StagedCopy> = Vec::new();
    for step in steps {
        match step {
            BuildStep::Copy { src, dst } => {
                let host_path = resolve_context_path(&canon_ctx, src)?;
                copy_steps.push(StagedCopy {
                    root_dir: canon_ctx.clone(),
                    host_path,
                    dst: dst.clone(),
                    apply_ignore: true,
                });
            }
            BuildStep::CopyFromStage { stage, src, dst } => {
                let stage_root = stage_roots.get(stage).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("extracted rootfs for build stage `{stage}` is not available"),
                    )
                })?;
                let canon_stage = fs::canonicalize(stage_root)?;
                let rel = src.trim_start_matches('/');
                let host_path = if rel.is_empty() {
                    canon_stage.clone()
                } else {
                    resolve_context_path(&canon_stage, rel)?
                };
                copy_steps.push(StagedCopy {
                    root_dir: canon_stage,
                    host_path,
                    dst: dst.clone(),
                    apply_ignore: false,
                });
            }
            _ => {}
        }
    }

    let mut script_lines = vec!["set -e".to_owned()];
    let mut copy_staged: Vec<bool> = Vec::with_capacity(copy_steps.len());
    let stdin_tar = if copy_steps.is_empty() {
        None
    } else {
        let stage_root = temp_staging_dir("cowfile-copy")?;
        let _guard = TempDirGuard(stage_root.clone());
        for (copy_idx, item) in copy_steps.iter().enumerate() {
            let slot_dir = stage_root.join(copy_idx.to_string());
            DirBuilder::new().mode(0o700).create(&slot_dir)?;
            let matcher = if item.apply_ignore {
                &ignore
            } else {
                &empty_ignore
            };
            let copied =
                copy_host_into_staging(&item.root_dir, &item.host_path, &slot_dir, matcher)?;
            copy_staged.push(copied);
        }
        let (tar_bytes, _) = pack_copy_archive(
            &MatrixCopySpec {
                host_path: stage_root.clone(),
                guest_path: "/tmp/.cowsh-build".to_owned(),
            },
            &[],
        )?;
        script_lines.push("trap 'rm -rf /tmp/.cowsh-build' EXIT".to_owned());
        script_lines.push(
            "rm -rf /tmp/.cowsh-build && mkdir -p /tmp/.cowsh-build && tar -xf - -C /tmp/.cowsh-build"
                .to_owned(),
        );
        Some(tar_bytes)
    };

    let mut copy_cursor = 0usize;
    for step in steps {
        match step {
            BuildStep::Env { key, value } => {
                if !is_valid_ident(key) || value.contains('\0') {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid ENV variable `{key}`"),
                    ));
                }
                script_lines.push(format!("export {key}={}", shell_single_quote(value)));
            }
            BuildStep::Workdir(wd) => {
                let wd_q = shell_single_quote(wd);
                script_lines.push(format!("mkdir -p {wd_q} && cd {wd_q}"));
            }
            BuildStep::Copy { .. } | BuildStep::CopyFromStage { .. } => {
                let item = &copy_steps[copy_cursor];
                let staged = copy_staged.get(copy_cursor).copied().unwrap_or(false);
                let src_stage = format!("/tmp/.cowsh-build/{copy_cursor}");
                if staged {
                    let dst_q = shell_single_quote(&item.dst);
                    if item.host_path.is_dir() {
                        script_lines.push(format!(
                            "mkdir -p {dst_q} && cp -a {src_stage}/. {dst_q}/ && rm -rf {src_stage}"
                        ));
                    } else {
                        let fname = item
                            .host_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .ok_or_else(|| {
                                io::Error::new(
                                    io::ErrorKind::InvalidInput,
                                    "COPY source has non-UTF-8 file name",
                                )
                            })?;
                        let src_file_q = shell_single_quote(&format!("{src_stage}/{fname}"));
                        if item.dst.ends_with('/') {
                            script_lines.push(format!(
                                "mkdir -p {dst_q} && cp -a {src_file_q} {dst_q} && rm -rf {src_stage}"
                            ));
                        } else {
                            let parent = Path::new(&item.dst)
                                .parent()
                                .and_then(|p| p.to_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or("/");
                            let parent_q = shell_single_quote(parent);
                            script_lines.push(format!(
                                "mkdir -p {parent_q} && cp -a {src_file_q} {dst_q} && rm -rf {src_stage}"
                            ));
                        }
                    }
                } else {
                    script_lines.push(format!("rm -rf {src_stage}"));
                }
                copy_cursor += 1;
            }
            BuildStep::Run(cmd) => {
                script_lines.push(cmd.clone());
            }
        }
    }

    if stdin_tar.is_some() {
        script_lines.push("rm -rf /tmp/.cowsh-build".to_owned());
    }

    Ok((script_lines.join("\n"), stdin_tar))
}

fn resolve_prior_stage_key(stages: &[CowfileStage], raw_ref: &str) -> Option<String> {
    if let Some(found) = stages.iter().find_map(|s| {
        s.alias
            .as_deref()
            .filter(|a| a.eq_ignore_ascii_case(raw_ref))
            .map(str::to_owned)
    }) {
        return Some(found);
    }
    if let Ok(idx) = raw_ref.parse::<usize>()
        && idx < stages.len()
    {
        return Some(stages[idx].alias.clone().unwrap_or_else(|| idx.to_string()));
    }
    None
}

/// Discovers a `Cowfile` (or `Dockerfile`) in `dir`, preferring `Cowfile` over `Dockerfile`.
pub fn find_cowfile(dir: &Path) -> Option<PathBuf> {
    for candidate in ["Cowfile", "cowfile", "Dockerfile"] {
        let p = dir.join(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Resolves `FROM` into either an existing local snapshot or an OCI image reference + default RAM/disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedBase {
    Snapshot(String),
    OciImage {
        image_ref: String,
        default_ram_mb: usize,
        default_disk_mb: u64,
    },
}

pub fn resolve_base(store: &Store, from: &str) -> io::Result<ResolvedBase> {
    let trimmed = from.trim();
    // If it looks like a plain snapshot name and already exists locally, branch from it.
    if !trimmed.contains(':')
        && !trimmed.contains('/')
        && validate_name(trimmed).is_ok()
        && let Ok(dir) = store.snapshot(trimmed)
        && dir.join("manifest.json").is_file()
    {
        return Ok(ResolvedBase::Snapshot(trimmed.to_owned()));
    }
    if let Some(preset) = oci::lookup_distro_preset(trimmed) {
        return Ok(ResolvedBase::OciImage {
            image_ref: preset.image.to_owned(),
            default_ram_mb: preset.default_ram_mb,
            default_disk_mb: preset.default_disk_mb,
        });
    }
    if trimmed == "default" {
        return Ok(ResolvedBase::Snapshot("default".to_owned()));
    }
    // Validate as an OCI image reference (e.g. python:3.12-slim, ghcr.io/org/app:v1).
    let _ = oci::parse_image_ref(trimmed)?;
    Ok(ResolvedBase::OciImage {
        image_ref: trimmed.to_owned(),
        default_ram_mb: 512,
        default_disk_mb: 4096,
    })
}

/// Reads the cached `cowfile.sha256` sidecar from a snapshot directory, if present.
pub fn read_cached_build_hash(snapshot_dir: &Path) -> Option<String> {
    let bytes = read_regular_file_bounded(&snapshot_dir.join("cowfile.sha256"), 4096).ok()?;
    let raw = String::from_utf8(bytes).ok()?;
    let trimmed = raw.trim();
    (trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| trimmed.to_owned())
}

/// Writes `cowfile.sha256` atomically into a snapshot directory.
pub fn write_cached_build_hash(snapshot_dir: &Path, hash: &str) -> io::Result<()> {
    write_file_atomic_nofollow(
        &snapshot_dir.join("cowfile.sha256"),
        format!("{hash}\n").as_bytes(),
        0o600,
    )
}

const RUNTIME_CONFIG_FILE: &str = "cowfile.runtime.json";

/// Reads the persisted `cowfile.runtime.json` sidecar from a snapshot directory, if present.
pub fn read_runtime_config(snapshot_dir: &Path) -> Option<CowfileRuntime> {
    let bytes =
        read_regular_file_bounded(&snapshot_dir.join(RUNTIME_CONFIG_FILE), MAX_SIDECAR_BYTES)
            .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Writes `cowfile.runtime.json` atomically into a snapshot directory, or removes any stale
/// sidecar when `cfg` is empty.
pub fn write_runtime_config(snapshot_dir: &Path, cfg: &CowfileRuntime) -> io::Result<()> {
    let target = snapshot_dir.join(RUNTIME_CONFIG_FILE);
    if cfg.is_empty() {
        match fs::remove_file(&target) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        }
    }
    let bytes = serde_json::to_vec_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_file_atomic_nofollow(&target, &bytes, 0o600)
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        oci::remove_tree_force(&self.0);
    }
}

fn temp_staging_dir(label: &str) -> io::Result<PathBuf> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir();
    let mut attempt = 0u32;
    loop {
        let nonce = next_temp_nonce();
        let dir = base.join(format!(
            "cowsh-{label}-{}-{nanos}-{nonce}",
            std::process::id()
        ));
        match DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

fn resolve_context_path(context_dir: &Path, rel: &str) -> io::Result<PathBuf> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("COPY source `{rel}` must be relative to the build context"),
        ));
    }
    let canon_ctx = fs::canonicalize(context_dir)?;
    let joined = canon_ctx.join(rel_path);
    let canon_src = fs::canonicalize(&joined).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("COPY source `{rel}` not found in build context: {err}"),
        )
    })?;
    if !canon_src.starts_with(&canon_ctx) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("COPY source `{rel}` escapes the build context directory"),
        ));
    }
    Ok(canon_src)
}

#[derive(Debug, Clone)]
struct IgnoreRule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    segments: Vec<String>,
}

/// Zero-dependency `.cowshignore` / `.dockerignore` matcher for `Cowfile` build contexts.
#[derive(Debug, Clone, Default)]
pub struct IgnoreMatcher {
    raw: Option<String>,
    rules: Vec<IgnoreRule>,
    has_negations: bool,
}

impl IgnoreMatcher {
    /// Loads `.cowshignore` (preferred) or `.dockerignore` from `context_dir`, if present.
    pub fn load(context_dir: &Path) -> io::Result<Self> {
        for filename in [".cowshignore", ".dockerignore"] {
            let path = context_dir.join(filename);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_file() => {
                    let bytes = read_regular_file_bounded(&path, MAX_IGNORE_FILE_BYTES)?;
                    let raw = String::from_utf8(bytes)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    return Ok(Self::parse(&raw));
                }
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "ignore file `{}` must be a regular non-symlink file",
                            path.display()
                        ),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(Self::default())
    }

    /// Parses ignore rules from `.cowshignore` / `.dockerignore` text.
    pub fn parse(raw: &str) -> Self {
        let mut rules = Vec::new();
        let mut has_negations = false;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (negated, rest) = if let Some(after_bang) = trimmed.strip_prefix('!') {
                (true, after_bang.trim())
            } else {
                (false, trimmed)
            };
            if rest.is_empty() {
                continue;
            }
            let dir_only = rest.ends_with('/');
            let mut pat = rest.trim_end_matches('/');
            let leading_slash = pat.starts_with('/');
            pat = pat.trim_start_matches('/').trim_start_matches("./");
            let segments: Vec<String> = pat
                .split('/')
                .filter(|s| !s.is_empty() && *s != ".")
                .map(str::to_owned)
                .collect();
            if segments.is_empty() {
                continue;
            }
            let anchored = leading_slash || segments.len() > 1;
            if negated {
                has_negations = true;
            }
            rules.push(IgnoreRule {
                negated,
                dir_only,
                anchored,
                segments,
            });
        }
        Self {
            raw: Some(raw.to_owned()),
            rules,
            has_negations,
        }
    }

    pub fn raw_contents(&self) -> Option<&str> {
        self.raw.as_deref()
    }

    /// Returns `true` if `rel` (relative to the build context root) is ignored.
    pub fn is_ignored(&self, rel: &Path, is_dir: bool) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let segs: Vec<&str> = rel
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect();
        if segs.is_empty() {
            return false;
        }
        let mut ignored = false;
        for rule in &self.rules {
            if rule_matches(rule, &segs, is_dir) {
                ignored = !rule.negated;
            }
        }
        ignored
    }

    /// Returns `true` when an ignored directory can be pruned without descending into it.
    fn can_prune_dir(&self, rel: &Path) -> bool {
        !self.has_negations && self.is_ignored(rel, true)
    }
}

fn rule_matches(rule: &IgnoreRule, segs: &[&str], is_dir: bool) -> bool {
    if rule.anchored {
        if (!rule.dir_only || is_dir) && glob_match_segments(&rule.segments, segs) {
            return true;
        }
        // A positive rule matching an ancestor directory ignores everything underneath it.
        if !rule.negated && segs.len() > 1 {
            for prefix_len in 1..segs.len() {
                if glob_match_segments(&rule.segments, &segs[..prefix_len]) {
                    return true;
                }
            }
        }
        false
    } else {
        let pat = &rule.segments[0];
        if (!rule.dir_only || is_dir) && glob_match_str(pat, segs[segs.len() - 1]) {
            return true;
        }
        if !rule.negated && segs.len() > 1 {
            for &ancestor in &segs[..segs.len() - 1] {
                if glob_match_str(pat, ancestor) {
                    return true;
                }
            }
        }
        false
    }
}

fn glob_match_segments(pat: &[String], segs: &[&str]) -> bool {
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_si = 0usize;

    while si < segs.len() {
        if pi < pat.len() && pat[pi] == "**" {
            star_pi = Some(pi);
            pi += 1;
            star_si = si;
        } else if pi < pat.len() && glob_match_str(&pat[pi], segs[si]) {
            pi += 1;
            si += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_si += 1;
            si = star_si;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == "**" {
        pi += 1;
    }
    pi == pat.len()
}

fn glob_match_str(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn hash_field(hasher: &mut Sha256, tag: &[u8], data: &[u8]) {
    hasher.update(&(tag.len() as u64).to_le_bytes());
    hasher.update(tag);
    hasher.update(&(data.len() as u64).to_le_bytes());
    hasher.update(data);
}

fn hash_u64(hasher: &mut Sha256, tag: &[u8], value: u64) {
    hash_field(hasher, tag, &value.to_le_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, tag: &[u8], value: Option<&str>) {
    match value {
        Some(s) => {
            hash_field(hasher, tag, b"1");
            hash_field(hasher, b"VAL", s.as_bytes());
        }
        None => hash_field(hasher, tag, b"0"),
    }
}

fn copy_host_into_staging(
    context_root: &Path,
    src: &Path,
    dst_dir: &Path,
    ignore: &IgnoreMatcher,
) -> io::Result<bool> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        let rel = src.strip_prefix(context_root).unwrap_or(Path::new(""));
        if !rel.as_os_str().is_empty() && ignore.can_prune_dir(rel) {
            return Ok(false);
        }
        let mut any = false;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_dst = dst_dir.join(entry.file_name());
            if copy_entry_recursive(context_root, &child_src, &child_dst, ignore, 1)? {
                any = true;
            }
        }
        Ok(any)
    } else {
        let rel = src.strip_prefix(context_root).unwrap_or(src);
        if ignore.is_ignored(rel, false) {
            return Ok(false);
        }
        let fname = src.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "COPY source has no file name")
        })?;
        copy_entry_recursive(context_root, src, &dst_dir.join(fname), ignore, 1)
    }
}

fn copy_entry_recursive(
    context_root: &Path,
    src: &Path,
    dst: &Path,
    ignore: &IgnoreMatcher,
    depth: usize,
) -> io::Result<bool> {
    if depth > MAX_WALK_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("COPY directory tree exceeds maximum depth ({MAX_WALK_DEPTH})"),
        ));
    }
    let meta = fs::symlink_metadata(src)?;
    let ft = meta.file_type();
    let rel = src.strip_prefix(context_root).unwrap_or(src);
    if ft.is_dir() {
        if ignore.can_prune_dir(rel) {
            return Ok(false);
        }
        let mut child_copied = false;
        let mut created_dir = false;
        if !ignore.is_ignored(rel, true) {
            DirBuilder::new().mode(0o700).create(dst)?;
            created_dir = true;
        }
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_rel = child_src.strip_prefix(context_root).unwrap_or(&child_src);
            let child_is_dir = fs::symlink_metadata(&child_src)?.file_type().is_dir();
            if !child_is_dir && ignore.is_ignored(child_rel, false) {
                continue;
            }
            if !created_dir {
                fs::create_dir_all(dst)?;
                created_dir = true;
            }
            if copy_entry_recursive(
                context_root,
                &child_src,
                &dst.join(entry.file_name()),
                ignore,
                depth + 1,
            )? {
                child_copied = true;
            }
        }
        if created_dir {
            if !child_copied && ignore.is_ignored(rel, true) {
                let _ = fs::remove_dir(dst);
                return Ok(false);
            }
            let _ = fs::set_permissions(dst, meta.permissions());
            return Ok(true);
        }
        return Ok(false);
    }
    if ignore.is_ignored(rel, false) {
        return Ok(false);
    }
    if ft.is_symlink() {
        let target = fs::read_link(src)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dst)?;
        return Ok(true);
    }
    if ft.is_file() {
        let mut src_file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(src)?;
        let opened_meta = src_file.metadata()?;
        if !opened_meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "COPY source `{}` changed to non-regular file",
                    src.display()
                ),
            ));
        }
        let mut dst_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dst)?;
        io::copy(&mut src_file, &mut dst_file)?;
        dst_file.set_permissions(opened_meta.permissions())?;
        return Ok(true);
    }
    Ok(false)
}

fn hash_path_recursive(
    context_root: &Path,
    root: &Path,
    path: &Path,
    ignore: &IgnoreMatcher,
    hasher: &mut Sha256,
    depth: usize,
) -> io::Result<()> {
    if depth > MAX_WALK_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("COPY directory tree exceeds maximum depth ({MAX_WALK_DEPTH})"),
        ));
    }
    let meta = fs::symlink_metadata(path)?;
    let ctx_rel = path.strip_prefix(context_root).unwrap_or(path);
    if meta.is_dir() {
        if !ctx_rel.as_os_str().is_empty() && ignore.can_prune_dir(ctx_rel) {
            return Ok(());
        }
        if ctx_rel.as_os_str().is_empty() || !ignore.is_ignored(ctx_rel, true) {
            let rel = path.strip_prefix(root).unwrap_or(path);
            hash_field(hasher, b"DIR", rel.as_os_str().as_bytes());
            hash_field(
                hasher,
                b"MODE",
                &(meta.permissions().mode() & 0o7777).to_le_bytes(),
            );
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(path)?
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for child in entries {
            hash_path_recursive(context_root, root, &child, ignore, hasher, depth + 1)?;
        }
        return Ok(());
    }
    if ignore.is_ignored(ctx_rel, false) {
        return Ok(());
    }
    let rel = path.strip_prefix(root).unwrap_or(path);
    if meta.file_type().is_symlink() {
        hash_field(hasher, b"LINK", rel.as_os_str().as_bytes());
        let target = fs::read_link(path)?;
        hash_field(hasher, b"TARGET", target.as_os_str().as_bytes());
    } else if meta.is_file() {
        hash_field(hasher, b"FILE", rel.as_os_str().as_bytes());
        hash_field(
            hasher,
            b"MODE",
            &(meta.permissions().mode() & 0o7777).to_le_bytes(),
        );
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let opened_meta = file.metadata()?;
        if !opened_meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("COPY source `{}` is not a regular file", path.display()),
            ));
        }
        let mut file_hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            total = total.saturating_add(n as u64);
            file_hasher.update(&buf[..n]);
        }
        hash_u64(hasher, b"LEN", total);
        hash_field(hasher, b"SHA", &file_hasher.finalize());
    }
    Ok(())
}

fn join_continued_lines(input: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut start_line = 0usize;

    for (idx, line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed_end = line.trim_end();
        if buf.is_empty() {
            if trimmed_end.trim_start().starts_with('#') || trimmed_end.is_empty() {
                continue;
            }
            start_line = line_no;
        } else if trimmed_end.trim_start().starts_with('#') {
            // Comments inside multi-line continuations are skipped in Dockerfile syntax.
            continue;
        }

        let trailing_backslashes = trimmed_end
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count();
        if trailing_backslashes % 2 == 1 {
            buf.push_str(&trimmed_end[..trimmed_end.len() - 1]);
            buf.push(' ');
        } else {
            buf.push_str(line);
            out.push((start_line, std::mem::take(&mut buf)));
        }
    }
    if !buf.is_empty() {
        out.push((start_line, buf));
    }
    out
}

fn split_instruction(line: &str) -> (&str, &str) {
    match line.find(|c: char| c.is_ascii_whitespace()) {
        Some(pos) => (&line[..pos], &line[pos..]),
        None => (line, ""),
    }
}

fn expand_vars(input: &str, vars: &HashMap<String, String>) -> String {
    if vars.is_empty() || !input.contains('$') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(close) = input[i + 2..].find('}') {
                    let key = &input[i + 2..i + 2 + close];
                    if let Some(val) = vars.get(key) {
                        out.push_str(val);
                        i = i + 2 + close + 1;
                        continue;
                    }
                }
            } else {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end > start {
                    let key = &input[start..end];
                    if let Some(val) = vars.get(key) {
                        out.push_str(val);
                        i = end;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn reject_control_chars(s: &str, field: &str) -> Result<(), String> {
    if s.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters"));
    }
    Ok(())
}

fn reject_control_or_ws(s: &str, field: &str) -> Result<(), String> {
    if s.is_empty() || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "{field} must not be empty or contain whitespace/control characters"
        ));
    }
    Ok(())
}

fn validate_stage_alias(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.starts_with('.')
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid FROM stage alias `{name}`"));
    }
    Ok(())
}

fn normalize_guest_abs_path(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                if let Some(s) = seg.to_str() {
                    parts.push(s);
                }
            }
            Component::ParentDir => {
                parts.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    if parts.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn parse_from_arg(rest: &str) -> Result<(String, Option<String>), String> {
    let mut tokens = rest.split_whitespace();
    let mut base = None;
    let mut alias = None;
    while let Some(tok) = tokens.next() {
        if tok.starts_with("--platform=") {
            return Err("FROM --platform= is not supported (cowsh runs linux/arm64 only)".into());
        }
        if tok.eq_ignore_ascii_case("AS") {
            if alias.is_some() {
                return Err("duplicate AS clause in FROM".to_owned());
            }
            let name = tokens
                .next()
                .ok_or_else(|| "FROM AS requires a stage alias".to_owned())?;
            alias = Some(name.to_owned());
            continue;
        }
        if base.is_none() {
            base = Some(tok.to_owned());
        } else {
            return Err(format!("unexpected FROM argument `{tok}`"));
        }
    }
    let base =
        base.ok_or_else(|| "FROM requires a distro, OCI image, or snapshot name".to_owned())?;
    Ok((base, alias))
}

fn parse_size_mb(raw: &str, min_mb: u64, max_mb: u64) -> Result<u64, String> {
    let s = raw.trim().to_ascii_lowercase();
    let (num_str, mult) = if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix('g')) {
        (n.trim(), 1024u64)
    } else if let Some(n) = s
        .strip_suffix("mib")
        .or_else(|| s.strip_suffix("mb"))
        .or_else(|| s.strip_suffix('m'))
    {
        (n.trim(), 1u64)
    } else {
        (s.as_str(), 1u64)
    };
    let n: u64 = num_str
        .parse()
        .map_err(|_| format!("invalid size `{raw}`; expected integer MiB or e.g. 512M / 4G"))?;
    let mb = n
        .checked_mul(mult)
        .ok_or_else(|| format!("size overflow in `{raw}`"))?;
    if mb < min_mb || mb > max_mb {
        return Err(format!("size must be between {min_mb} and {max_mb} MiB"));
    }
    Ok(mb)
}

fn parse_env_pairs(rest: &str) -> Result<Vec<(String, String)>, String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err("ENV requires KEY=VALUE or KEY VALUE".into());
    }
    // Check if first token has `=`: Dockerfile `ENV K1=V1 K2=V2` form vs legacy `ENV KEY VALUE` form.
    let first_tok_end = trimmed
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(trimmed.len());
    if !trimmed[..first_tok_end].contains('=') {
        let key = trimmed[..first_tok_end].trim();
        let val = unquote(trimmed[first_tok_end..].trim());
        if !is_valid_ident(key) {
            return Err(format!("invalid ENV variable name `{key}`"));
        }
        return Ok(vec![(key.to_owned(), val)]);
    }

    let tokens = split_shell_words(trimmed)?;
    let mut pairs = Vec::new();
    for tok in tokens {
        let Some((key, val)) = tok.split_once('=') else {
            return Err(format!("invalid ENV entry `{tok}`; expected KEY=VALUE"));
        };
        if !is_valid_ident(key) {
            return Err(format!("invalid ENV variable name `{key}`"));
        }
        pairs.push((key.to_owned(), val.to_owned()));
    }
    Ok(pairs)
}

fn parse_copy_args(rest: &str) -> Result<(Option<String>, String, String), String> {
    let trimmed = rest.trim();
    if trimmed.starts_with('[') {
        let arr: Vec<String> =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid COPY JSON array: {e}"))?;
        if arr.len() != 2 {
            return Err("COPY JSON form requires exactly [\"src\", \"dst\"]".into());
        }
        return Ok((None, arr[0].clone(), arr[1].clone()));
    }
    let words = split_shell_words(trimmed)?;
    let mut from_stage = None;
    let mut positional = Vec::new();
    for w in words {
        if let Some(stage) = w.strip_prefix("--from=") {
            if stage.is_empty() {
                return Err("COPY --from= requires a stage name or index".into());
            }
            from_stage = Some(stage.to_owned());
        } else if w.starts_with("--chown=") || w.starts_with("--chmod=") {
            return Err(format!("COPY option `{w}` is not supported"));
        } else {
            positional.push(w);
        }
    }
    if positional.len() != 2 {
        return Err("COPY requires `<src> <dst>`".into());
    }
    Ok((from_stage, positional[0].clone(), positional[1].clone()))
}

fn parse_run_or_cmd_arg(rest: &str, vars: &HashMap<String, String>) -> Result<String, String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err("command cannot be empty".into());
    }
    if trimmed.starts_with('[') {
        let arr: Vec<String> =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON exec array: {e}"))?;
        if arr.is_empty() {
            return Err("JSON exec array cannot be empty".into());
        }
        return Ok(arr
            .iter()
            .map(|a| shell_single_quote(&expand_vars(a, vars)))
            .collect::<Vec<_>>()
            .join(" "));
    }
    Ok(expand_vars(trimmed, vars))
}

fn resolve_guest_dst(dst: &str, workdir: &str) -> String {
    if dst.starts_with('/') {
        dst.to_owned()
    } else if dst == "." || dst == "./" {
        if workdir.ends_with('/') {
            workdir.to_owned()
        } else {
            format!("{workdir}/")
        }
    } else {
        format!(
            "{}/{}",
            workdir.trim_end_matches('/'),
            dst.trim_start_matches("./")
        )
    }
}

fn split_shell_words(s: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else {
                cur.push(ch);
            }
        } else {
            match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    in_word = true;
                }
                c if c.is_ascii_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                '\\' => {
                    in_word = true;
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                c => {
                    in_word = true;
                    cur.push(c);
                }
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".into());
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_err(line_no: usize, msg: impl Into<String>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("Cowfile line {line_no}: {}", msg.into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dockerfile_and_cowfile_directives() {
        let src = r#"
# Example Cowfile
ARG PY_VER=3.12
NAME pydev
FROM python:${PY_VER}-slim
MEMORY 512M
CPUS 2
DISK 4G
NET on
MATRIX alpine, ubuntu, debian

ENV PIP_NO_CACHE_DIR=1 APP_ENV="prod box"
WORKDIR /work
COPY requirements.txt .
RUN apt-get update && \
    apt-get install -y --no-install-recommends curl
COPY . /work
RUN ["pytest", "-q"]
EXPOSE 8000
CMD ["python3", "app.py"]
"#;
        let cf = Cowfile::parse(src, &[]).unwrap();
        assert_eq!(cf.name.as_deref(), Some("pydev"));
        assert_eq!(cf.from, "python:3.12-slim");
        assert_eq!(cf.memory_mb, Some(512));
        assert_eq!(cf.cpus, Some(2));
        assert_eq!(cf.disk_size_mb, Some(4096));
        assert_eq!(cf.net, Some(true));
        assert_eq!(cf.matrix, vec!["alpine", "ubuntu", "debian"]);
        assert!(cf.needs_warm_setup());
        assert!(cf.effective_net());
        assert_eq!(
            cf.steps,
            vec![
                BuildStep::Env {
                    key: "PIP_NO_CACHE_DIR".into(),
                    value: "1".into()
                },
                BuildStep::Env {
                    key: "APP_ENV".into(),
                    value: "prod box".into()
                },
                BuildStep::Workdir("/work".into()),
                BuildStep::Copy {
                    src: "requirements.txt".into(),
                    dst: "/work/".into()
                },
                BuildStep::Run(
                    "apt-get update &&      apt-get install -y --no-install-recommends curl".into()
                ),
                BuildStep::Copy {
                    src: ".".into(),
                    dst: "/work".into()
                },
                BuildStep::Run("'pytest' '-q'".into()),
            ]
        );
    }

    #[test]
    fn build_arg_overrides_default_and_hashes_deterministically() {
        let dir = temp_staging_dir("cowfile-hash").unwrap();
        let _guard = TempDirGuard(dir.clone());
        fs::write(dir.join("hello.txt"), b"v1\n").unwrap();

        let text = "ARG TAG=3.21\nFROM alpine:${TAG}\nCOPY hello.txt /app/hello.txt\nRUN cat /app/hello.txt\n";
        let cf1 = Cowfile::parse(text, &[]).unwrap();
        let cf2 = Cowfile::parse(text, &[("TAG".into(), "3.20".into())]).unwrap();
        assert_eq!(cf1.from, "alpine:3.21");
        assert_eq!(cf2.from, "alpine:3.20");

        let h1 = cf1.compute_build_hash(&dir).unwrap();
        let h1_again = cf1.compute_build_hash(&dir).unwrap();
        let h2 = cf2.compute_build_hash(&dir).unwrap();
        assert_eq!(h1, h1_again);
        assert_ne!(h1, h2);

        // Modifying a copied file changes the build hash.
        fs::write(dir.join("hello.txt"), b"v2\n").unwrap();
        let h1_modified = cf1.compute_build_hash(&dir).unwrap();
        assert_ne!(h1, h1_modified);

        // Compiling warm setup stages the file and cleans up /tmp/.cowsh-build.
        let (script, tar) = cf1.compile_warm_setup(&dir).unwrap();
        assert!(tar.is_some());
        assert!(script.contains("tar -xf - -C /tmp/.cowsh-build"));
        assert!(script.contains("trap 'rm -rf /tmp/.cowsh-build' EXIT"));
        assert!(script.contains(
            "cp -a '/tmp/.cowsh-build/0/hello.txt' '/app/hello.txt' && rm -rf /tmp/.cowsh-build/0"
        ));
        assert!(script.ends_with("rm -rf /tmp/.cowsh-build"));
    }

    #[test]
    fn frames_build_hash_scopes_args_and_rejects_unsupported_flags() {
        let dir = temp_staging_dir("cowfile-audit").unwrap();
        let _guard = TempDirGuard(dir.clone());
        fs::write(dir.join("a.txt"), b"x").unwrap();

        // Newline injection in ENV value cannot collide with an extra RUN step.
        let mut cf_nl = Cowfile::parse("FROM alpine\n", &[]).unwrap();
        cf_nl.steps.push(BuildStep::Env {
            key: "A".into(),
            value: "1\nRUN id".into(),
        });
        cf_nl.stages[0].steps = cf_nl.steps.clone();
        let cf_sep = Cowfile::parse("FROM alpine\nENV A=1\nRUN id\n", &[]).unwrap();
        assert_ne!(
            cf_nl.compute_build_hash(&dir).unwrap(),
            cf_sep.compute_build_hash(&dir).unwrap()
        );

        // Base digest and labels affect build hash.
        let h_no_base = cf_sep.compute_build_hash_with_base(&dir, None).unwrap();
        let h_base_a = cf_sep
            .compute_build_hash_with_base(&dir, Some("sha256:aaa"))
            .unwrap();
        let h_base_b = cf_sep
            .compute_build_hash_with_base(&dir, Some("sha256:bbb"))
            .unwrap();
        assert_ne!(h_no_base, h_base_a);
        assert_ne!(h_base_a, h_base_b);

        // Pre-FROM ARG is NOT visible in stage unless re-declared with bare ARG.
        let cf_scoped = Cowfile::parse(
            "ARG V=global\nFROM alpine:${V}\nENV X=$V\nARG V\nENV Y=$V\n",
            &[],
        )
        .unwrap();
        assert_eq!(cf_scoped.from, "alpine:global");
        assert_eq!(
            cf_scoped.steps,
            vec![
                BuildStep::Env {
                    key: "X".into(),
                    value: "$V".into()
                },
                BuildStep::Env {
                    key: "Y".into(),
                    value: "global".into()
                }
            ]
        );

        // Stage alias takes priority over numeric index.
        let cf_alias = Cowfile::parse(
            "FROM alpine AS s0\nFROM alpine AS 0\nFROM alpine\nCOPY --from=0 /a /b\n",
            &[],
        )
        .unwrap();
        assert_eq!(
            cf_alias.stages[2].steps,
            vec![BuildStep::CopyFromStage {
                stage: "0".into(),
                src: "/a".into(),
                dst: "/b".into()
            }]
        );

        // CMD resets at new FROM; pre-FROM stage instruction, --platform, --chown, AS .. rejected.
        let cf_reset = Cowfile::parse("FROM alpine\nCMD echo hi\nFROM alpine\n", &[]).unwrap();
        assert_eq!(cf_reset.cmd, None);
        assert!(Cowfile::parse("ENV A=1\nFROM alpine\n", &[]).is_err());
        assert!(Cowfile::parse("FROM --platform=linux/amd64 alpine\n", &[]).is_err());
        assert!(Cowfile::parse("FROM alpine AS ..\n", &[]).is_err());
        assert!(Cowfile::parse("FROM alpine\nCOPY --chown=1:1 a.txt /a\n", &[]).is_err());

        // Backslash parity: even trailing backslashes do not join next line.
        let lines = join_continued_lines("RUN echo foo\\\\\nRUN echo bar\n");
        assert_eq!(lines.len(), 2);

        // WORKDIR normalizes `.` and `..`.
        let cf_wd = Cowfile::parse("FROM alpine\nWORKDIR /a/b/../c/./d\n", &[]).unwrap();
        assert_eq!(cf_wd.steps, vec![BuildStep::Workdir("/a/c/d".into())]);

        // Ignored single-file COPY does not emit failing cp -a.
        fs::write(dir.join(".cowshignore"), "a.txt\n").unwrap();
        let cf_ign = Cowfile::parse("FROM alpine\nCOPY a.txt /app/a.txt\n", &[]).unwrap();
        let (ign_script, _) = cf_ign.compile_warm_setup(&dir).unwrap();
        assert!(!ign_script.contains("cp -a"));
    }

    #[test]
    fn rejects_copy_escaping_context_and_missing_from() {
        let dir = temp_staging_dir("cowfile-escape").unwrap();
        let _guard = TempDirGuard(dir.clone());

        assert!(Cowfile::parse("RUN echo hi\n", &[]).is_err());

        let cf = Cowfile::parse("FROM alpine\nCOPY ../secret /app/secret\n", &[]).unwrap();
        assert!(cf.compute_build_hash(&dir).is_err());
    }

    #[test]
    fn runtime_config_merges_env_wraps_workdir_and_roundtrips() {
        let dir = temp_staging_dir("cowfile-runtime").unwrap();
        let _guard = TempDirGuard(dir.clone());

        let src = r#"
FROM python:3.12-slim
ENV APP_ENV=staging APP_VERSION=1.0.0
ENV APP_ENV=production
WORKDIR /app
CMD ["python3", "server.py"]
"#;
        let cf = Cowfile::parse(src, &[]).unwrap();
        let rt = cf.runtime_config();
        assert_eq!(
            rt.env,
            vec![
                ("APP_ENV".into(), "production".into()),
                ("APP_VERSION".into(), "1.0.0".into()),
            ]
        );
        assert_eq!(rt.workdir.as_deref(), Some("/app"));
        assert_eq!(rt.cmd.as_deref(), Some("'python3' 'server.py'"));
        assert!(!rt.is_empty());

        let mut env = vec!["TERM=xterm-256color".into(), "APP_ENV=local".into()];
        rt.merge_env(&mut env);
        assert_eq!(
            env,
            vec![
                "TERM=xterm-256color".to_owned(),
                "APP_ENV=production".to_owned(),
                "APP_VERSION=1.0.0".to_owned(),
            ]
        );
        assert_eq!(
            rt.wrap_exec_command("python3 server.py"),
            "cd '/app' && python3 server.py"
        );

        write_runtime_config(&dir, &rt).unwrap();
        assert_eq!(read_runtime_config(&dir), Some(rt));

        // Writing an empty config removes the sidecar.
        write_runtime_config(&dir, &CowfileRuntime::default()).unwrap();
        assert_eq!(read_runtime_config(&dir), None);

        // Changing CMD invalidates the build hash.
        let cf_other_cmd = Cowfile::parse(
            "FROM python:3.12-slim\nENV APP_ENV=staging APP_VERSION=1.0.0\nENV APP_ENV=production\nWORKDIR /app\nCMD [\"python3\", \"other.py\"]\n",
            &[],
        )
        .unwrap();
        assert_ne!(
            cf.compute_build_hash(&dir).unwrap(),
            cf_other_cmd.compute_build_hash(&dir).unwrap()
        );
    }

    #[test]
    fn cowshignore_filters_build_hash_and_staged_copy_archive() {
        let dir = temp_staging_dir("cowfile-ignore").unwrap();
        let _guard = TempDirGuard(dir.clone());
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("target/debug")).unwrap();
        fs::write(dir.join("src/main.rs"), b"fn main() {}\n").unwrap();
        fs::write(dir.join("target/debug/app"), b"binary-v1").unwrap();
        fs::write(dir.join("debug.log"), b"log-v1").unwrap();
        fs::write(dir.join("important.log"), b"keep-me").unwrap();
        fs::write(
            dir.join(".cowshignore"),
            "# Ignore build outputs and logs\ntarget/\n*.log\n!important.log\n",
        )
        .unwrap();

        let matcher = IgnoreMatcher::load(&dir).unwrap();
        assert!(matcher.is_ignored(Path::new("target"), true));
        assert!(matcher.is_ignored(Path::new("target/debug/app"), false));
        assert!(matcher.is_ignored(Path::new("debug.log"), false));
        assert!(!matcher.is_ignored(Path::new("important.log"), false));
        assert!(!matcher.is_ignored(Path::new("src/main.rs"), false));

        let cf = Cowfile::parse("FROM alpine\nCOPY . /app\n", &[]).unwrap();
        let hash_before = cf.compute_build_hash(&dir).unwrap();

        // Modifying ignored files must not invalidate the build cache.
        fs::write(dir.join("target/debug/app"), b"binary-v2-changed").unwrap();
        fs::write(dir.join("debug.log"), b"log-v2-changed").unwrap();
        assert_eq!(cf.compute_build_hash(&dir).unwrap(), hash_before);

        // Modifying a negated (kept) file must invalidate the build cache.
        fs::write(dir.join("important.log"), b"keep-me-v2").unwrap();
        assert_ne!(cf.compute_build_hash(&dir).unwrap(), hash_before);

        // Ignored payloads must not appear in the staged tar archive.
        let (_script, tar_opt) = cf.compile_warm_setup(&dir).unwrap();
        let tar_bytes = tar_opt.expect("tar archive");
        let tar_lossy = String::from_utf8_lossy(&tar_bytes);
        assert!(tar_lossy.contains("main.rs"));
        assert!(tar_lossy.contains("important.log"));
        assert!(!tar_lossy.contains("debug.log"));
        assert!(!tar_lossy.contains("binary-v2-changed"));
    }

    #[test]
    fn parses_and_compiles_multistage_cowfile() {
        let dir = temp_staging_dir("cowfile-multistage").unwrap();
        let _guard = TempDirGuard(dir.clone());
        fs::write(dir.join("main.c"), b"int main(){return 0;}\n").unwrap();

        let src = r#"
FROM alpine:3.21 AS builder
WORKDIR /src
COPY main.c /src/main.c
RUN echo built > /out/app

FROM alpine:3.21
COPY --from=builder /out/app /usr/local/bin/app
CMD ["/usr/local/bin/app"]
"#;
        let cf = Cowfile::parse(src, &[]).unwrap();
        assert!(cf.is_multi_stage());
        assert_eq!(cf.stages.len(), 2);
        assert_eq!(cf.stages[0].alias.as_deref(), Some("builder"));
        assert_eq!(cf.stages[1].alias, None);
        assert_eq!(
            cf.stages[1].steps,
            vec![BuildStep::CopyFromStage {
                stage: "builder".into(),
                src: "/out/app".into(),
                dst: "/usr/local/bin/app".into(),
            }]
        );

        let h1 = cf.compute_build_hash(&dir).unwrap();
        assert_eq!(h1.len(), 64);

        let stage_root = temp_staging_dir("cowfile-stage-root").unwrap();
        let _stage_guard = TempDirGuard(stage_root.clone());
        fs::create_dir_all(stage_root.join("out")).unwrap();
        fs::write(stage_root.join("out/app"), b"compiled-binary").unwrap();

        let mut roots = HashMap::new();
        roots.insert("builder".to_owned(), stage_root);
        let (script, tar_opt) =
            compile_stage_warm_setup(&cf.stages[1].steps, &dir, &roots).unwrap();
        let tar_bytes = tar_opt.expect("stage copy tar");
        assert!(String::from_utf8_lossy(&tar_bytes).contains("compiled-binary"));
        assert!(script.contains("/usr/local/bin/app"));

        // Unknown --from stage must fail at parse time.
        assert!(Cowfile::parse("FROM alpine\nCOPY --from=missing /a /b\n", &[]).is_err());
    }
}
