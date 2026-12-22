use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const MAX_SKILL_FILE_BYTES: usize = 1024 * 1024;

/// Embedded open Agent Skill (`SKILL.md`) following the Vercel `skills` / agentskills.io standard.
pub const SKILL_MD: &str = include_str!("../assets/skill/SKILL.md");

/// Embedded CLI & MCP quick reference bundled alongside `SKILL.md`.
pub const CLI_AND_MCP_REF_MD: &str = include_str!("../assets/skill/references/cli-and-mcp.md");

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillPrintTarget {
    Skill,
    Reference,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillStatus {
    UpToDate,
    Outdated,
    Source,
    Unrecognized,
    Symlink,
}

impl SkillStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UpToDate => "up-to-date",
            Self::Outdated => "outdated",
            Self::Source => "source",
            Self::Unrecognized => "unrecognized",
            Self::Symlink => "symlink",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallAction {
    Created,
    Updated,
    Unchanged,
    WouldCreate,
    WouldUpdate,
    Skipped,
}

impl InstallAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::WouldCreate => "would-create",
            Self::WouldUpdate => "would-update",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveAction {
    Removed,
    WouldRemove,
    Skipped,
}

impl RemoveAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::WouldRemove => "would-remove",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentTarget {
    pub id: &'static str,
    pub display_name: &'static str,
    pub project_rel: &'static str,
    pub global_rel: &'static str,
    pub detect_dirs: &'static [&'static str],
    pub legacy_global_rels: &'static [&'static str],
}

/// Supported AI coding agents and their standard Agent Skills directories
/// (aligned with `vercel-labs/skills` / `skills.sh` and native agent paths).
pub const AGENT_TARGETS: &[AgentTarget] = &[
    AgentTarget {
        id: "claude-code",
        display_name: "Claude Code",
        project_rel: ".claude/skills/cowsh",
        global_rel: ".claude/skills/cowsh",
        detect_dirs: &[".claude"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "codex",
        display_name: "Codex / Cline / Warp / Zed",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".agents/skills/cowsh",
        detect_dirs: &[".agents", ".codex"],
        legacy_global_rels: &[".codex/skills/cowsh"],
    },
    AgentTarget {
        id: "cursor",
        display_name: "Cursor",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".cursor/skills/cowsh",
        detect_dirs: &[".cursor"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "gemini-cli",
        display_name: "Gemini CLI",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".gemini/skills/cowsh",
        detect_dirs: &[".gemini"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "antigravity",
        display_name: "Antigravity",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".gemini/config/skills/cowsh",
        detect_dirs: &[".gemini/antigravity", ".gemini/config"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "windsurf",
        display_name: "Windsurf",
        project_rel: ".windsurf/skills/cowsh",
        global_rel: ".codeium/windsurf/skills/cowsh",
        detect_dirs: &[".codeium/windsurf"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "opencode",
        display_name: "OpenCode",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".config/opencode/skills/cowsh",
        detect_dirs: &[".config/opencode", ".opencode"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "github-copilot",
        display_name: "GitHub Copilot",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".copilot/skills/cowsh",
        detect_dirs: &[".copilot"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "openclaw",
        display_name: "OpenClaw",
        project_rel: "skills/cowsh",
        global_rel: ".openclaw/skills/cowsh",
        detect_dirs: &[".openclaw"],
        legacy_global_rels: &[],
    },
    AgentTarget {
        id: "universal",
        display_name: "Universal (.agents/skills)",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".config/agents/skills/cowsh",
        detect_dirs: &[".config/agents"],
        legacy_global_rels: &[],
    },
];

pub fn skill_help() -> &'static str {
    r#"cowsh skill — Manage the built-in cowsh Agent Skill (SKILL.md + references/cli-and-mcp.md)

USAGE:
    cowsh skill install [AGENT,...] [-a|--agent AGENT|all] [-g|--global] [--dir PATH] [--dry-run] [--force] [--json]
    cowsh skill update  [AGENT,...] [-a|--agent AGENT|all] [-g|--global | --all] [--dir PATH] [--dry-run] [--force] [--json]
    cowsh skill list    [-g|--global | --all] [--dir PATH] [--json]
    cowsh skill remove  [AGENT,...] [-a|--agent AGENT|all] [-g|--global] [--dir PATH] [--dry-run] [--force] [--json]
    cowsh skill print   [--ref|--reference | --all]

SUBCOMMANDS:
    install, add      Install SKILL.md and references/cli-and-mcp.md (auto-detects agents with --global;
                      defaults to `.agents/skills/cowsh` in project scope).
    update, upgrade   Update already-installed outdated cowsh skill copies in place.
    list, ls          Show installed cowsh skill locations, status, and detected global agents.
    remove, rm        Remove installed cowsh skill copies (protects repo source & foreign SKILL.md).
    print, show       Print embedded SKILL.md (or --ref for cli-and-mcp.md, --all for both).

OPTIONS:
    -a, --agent LIST  Comma-separated agent IDs (or `all`). Also accepts aliases:
                      claude, codex, cline, warp, zed, cursor, gemini, agy, windsurf,
                      opencode, copilot, openclaw, universal, amp, replit.
    -g, --global      Target user-global skill directories under $HOME.
    --all             With `list`/`update`: inspect or update both global and project scopes.
    --dir, --project  Project root directory for project scope (cannot be combined with --global).
    --dry-run         Preview actions without modifying the filesystem.
    --force           Bypass repo-source, unrecognized-SKILL.md, and symlink safety guards.
    --json            Emit machine-readable JSON to stdout.
    --ref, --reference  With `print`: print references/cli-and-mcp.md.
    -h, --help        Show this help.

SUPPORTED AGENTS:
    claude-code, codex, cursor, gemini-cli, antigravity, windsurf, opencode,
    github-copilot, openclaw, universal"#
}

pub fn lookup_agent(raw: &str) -> Option<&'static AgentTarget> {
    let norm = raw.trim().to_ascii_lowercase();
    let canonical = match norm.as_str() {
        "claude" | "claude-code" => "claude-code",
        "codex" | "cline" | "warp" | "zed" => "codex",
        "cursor" => "cursor",
        "gemini" | "gemini-cli" => "gemini-cli",
        "antigravity" | "agy" => "antigravity",
        "windsurf" => "windsurf",
        "opencode" => "opencode",
        "copilot" | "github-copilot" => "github-copilot",
        "openclaw" => "openclaw",
        "universal" | "amp" | "replit" => "universal",
        _ => norm.as_str(),
    };
    AGENT_TARGETS.iter().find(|t| t.id == canonical)
}

pub fn supported_agent_ids() -> String {
    AGENT_TARGETS
        .iter()
        .map(|t| t.id)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn detect_global_agents(home: &Path) -> Vec<&'static AgentTarget> {
    AGENT_TARGETS
        .iter()
        .filter(|t| t.detect_dirs.iter().any(|rel| home.join(rel).exists()))
        .collect()
}

fn resolve_targets(
    agents: &[String],
    global: bool,
    home: &Path,
) -> Result<Vec<&'static AgentTarget>, String> {
    if agents.is_empty() {
        if global {
            let detected = detect_global_agents(home);
            if !detected.is_empty() {
                return Ok(detected);
            }
            // Default global fallback when no agent home directory exists yet.
            return Ok(vec![lookup_agent("codex").unwrap()]);
        }
        // Project default: `.agents/skills/cowsh` (shared by Codex, Cursor, Gemini CLI,
        // Antigravity, OpenCode, Copilot, Warp, Zed).
        return Ok(vec![lookup_agent("universal").unwrap()]);
    }

    let mut out = Vec::new();
    for raw in agents {
        if raw.eq_ignore_ascii_case("all") {
            return Ok(AGENT_TARGETS.iter().collect());
        }
        let target = lookup_agent(raw).ok_or_else(|| {
            format!(
                "unknown agent `{raw}`; supported agents: {}, or `all`",
                supported_agent_ids()
            )
        })?;
        if !out
            .iter()
            .any(|existing: &&AgentTarget| existing.id == target.id)
        {
            out.push(target);
        }
    }
    Ok(out)
}

fn target_skill_dir(
    target: &AgentTarget,
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> PathBuf {
    if global {
        home.join(target.global_rel)
    } else {
        project_dir.join(target.project_rel)
    }
}

fn target_skill_dirs(
    target: &AgentTarget,
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> Vec<PathBuf> {
    let mut dirs = vec![target_skill_dir(target, global, home, project_dir)];
    if global {
        for legacy in target.legacy_global_rels {
            dirs.push(home.join(legacy));
        }
    }
    dirs
}

fn home_dir() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "HOME environment variable is not set or is empty",
            )
        })
}

fn resolve_cwd(project_dir: Option<&Path>) -> io::Result<PathBuf> {
    match project_dir {
        Some(p) => Ok(p.to_path_buf()),
        None => std::env::current_dir(),
    }
}

fn strip_yaml_inline_comment(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return &raw[..=end + 1];
        }
        return raw;
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        if let Some(end) = rest.find('\'') {
            return &raw[..=end + 1];
        }
        return raw;
    }
    let bytes = raw.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return raw[..i].trim_end();
        }
    }
    raw
}

/// Checks whether `content` has top-level YAML frontmatter declaring `name: cowsh`.
pub fn is_cowsh_skill_file(content: &str) -> bool {
    let trimmed = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = trimmed.lines().map(|l| l.strip_suffix('\r').unwrap_or(l));
    if lines.next().map(str::trim) != Some("---") {
        return false;
    }
    for line in lines {
        if line.trim() == "---" || line.trim() == "..." {
            break;
        }
        // Only match top-level non-indented `name:` keys.
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        if let Some(rest) = line.strip_prefix("name:") {
            let val = strip_yaml_inline_comment(rest.trim()).trim();
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(val);
            return unquoted.trim() == "cowsh";
        }
    }
    false
}

/// Returns `true` when `dir` is the `cowsh` repository's own tracked `skills/cowsh` directory.
pub fn is_repo_source_dir(dir: &Path, project_dir: &Path) -> bool {
    let candidate = project_dir.join("skills/cowsh");
    let same = match (fs::canonicalize(dir), fs::canonicalize(&candidate)) {
        (Ok(a), Ok(b)) => a == b,
        _ => dir == candidate,
    };
    same && project_dir
        .join("crates/cowsh-cli/assets/skill/SKILL.md")
        .is_file()
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Checks every ancestor component strictly between `base` and `target` (excluding `base`
/// itself and excluding the leaf `target`) for symlinks.
fn find_symlink_ancestor(base: &Path, target: &Path) -> Option<PathBuf> {
    let rel = target.strip_prefix(base).ok()?;
    let mut cur = base.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    if components.len() <= 1 {
        return None;
    }
    for comp in &components[..components.len() - 1] {
        cur.push(comp);
        if is_symlink(&cur) {
            return Some(cur);
        }
    }
    None
}

fn read_to_string_capped(path: &Path, max_bytes: usize) -> io::Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > max_bytes as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {max_bytes} bytes", path.display()),
        ));
    }
    let mut buf = Vec::new();
    File::open(path)?
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {max_bytes} bytes", path.display()),
        ));
    }
    String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn file_matches_exact(path: &Path, expected: &str) -> (bool, bool) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            let matches = read_to_string_capped(path, MAX_SKILL_FILE_BYTES)
                .map(|c| c == expected)
                .unwrap_or(false);
            (true, matches)
        }
        _ => (false, false),
    }
}

fn write_file_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("no parent directory for {}", path.display()),
        )
    })?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("skill-file");
    for _ in 0..16 {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp_path = parent.join(format!(
            ".{file_name}.cowsh-tmp-{}-{seq}-{nanos}",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp_path)
        {
            Ok(mut file) => {
                let write_res = file
                    .write_all(contents.as_bytes())
                    .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o644)))
                    .and_then(|()| file.sync_all());
                drop(file);
                if let Err(err) = write_res {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(err);
                }
                if let Err(err) = fs::rename(&tmp_path, path) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(err);
                }
                if let Ok(dir) = File::open(parent) {
                    let _ = dir.sync_all();
                }
                return Ok(());
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("failed to allocate temp file next to {}", path.display()),
    ))
}

fn shell_quote_if_needed(raw: &str) -> String {
    if !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
    {
        return raw.to_owned();
    }
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn build_reinstall_hint(global: bool, explicit_project_dir: Option<&Path>) -> String {
    if global {
        "cowsh skill update --global".to_owned()
    } else if let Some(dir) = explicit_project_dir {
        format!(
            "cowsh skill update --dir {}",
            shell_quote_if_needed(&dir.to_string_lossy())
        )
    } else {
        "cowsh skill update".to_owned()
    }
}

fn outdated_reason(skill_matches: bool, ref_exists: bool, ref_matches: bool) -> String {
    let ver = env!("CARGO_PKG_VERSION");
    match (skill_matches, ref_exists, ref_matches) {
        (false, false, _) => {
            format!("SKILL.md differs from bundled v{ver} and references/cli-and-mcp.md is missing")
        }
        (false, true, false) => {
            format!("SKILL.md and references/cli-and-mcp.md differ from bundled v{ver}")
        }
        (false, true, true) => format!("SKILL.md differs from bundled v{ver}"),
        (true, false, _) => "references/cli-and-mcp.md is missing".to_owned(),
        (true, true, false) => {
            format!("references/cli-and-mcp.md differs from bundled v{ver}")
        }
        (true, true, true) => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallResultEntry {
    pub path: PathBuf,
    pub agents: Vec<&'static str>,
    pub action: InstallAction,
    pub reason: Option<String>,
}

fn apply_install_to_dir(
    dir: &Path,
    labels: Vec<&'static str>,
    global: bool,
    home: &Path,
    project_dir: &Path,
    dry_run: bool,
    force: bool,
) -> Result<InstallResultEntry, String> {
    let base = if global { home } else { project_dir };
    if let Some(sym_ancestor) = find_symlink_ancestor(base, dir)
        && !force
    {
        return Ok(InstallResultEntry {
            path: dir.to_path_buf(),
            agents: labels,
            action: InstallAction::Skipped,
            reason: Some(format!(
                "ancestor path `{}` is a symlink (pass --force to override)",
                sym_ancestor.display()
            )),
        });
    }
    let is_dir_symlink = is_symlink(dir);
    let repo_source = !global && is_repo_source_dir(dir, project_dir);

    if is_dir_symlink && !force {
        return Ok(InstallResultEntry {
            path: dir.to_path_buf(),
            agents: labels,
            action: InstallAction::Skipped,
            reason: Some("target path is a symlink (pass --force to replace)".to_owned()),
        });
    }

    let skill_path = dir.join("SKILL.md");
    let ref_path = dir.join("references/cli-and-mcp.md");

    let (skill_exists, skill_matches) = if is_dir_symlink {
        (false, false)
    } else {
        file_matches_exact(&skill_path, SKILL_MD)
    };
    let (ref_exists, ref_matches) = if is_dir_symlink {
        (false, false)
    } else {
        file_matches_exact(&ref_path, CLI_AND_MCP_REF_MD)
    };

    let skill_file_exists_any = !is_dir_symlink && fs::symlink_metadata(&skill_path).is_ok();
    let ref_file_is_symlink = !is_dir_symlink && is_symlink(&ref_path);
    let refs_dir_is_symlink = !is_dir_symlink && is_symlink(&dir.join("references"));

    if (ref_file_is_symlink || refs_dir_is_symlink) && !force {
        return Ok(InstallResultEntry {
            path: dir.to_path_buf(),
            agents: labels,
            action: InstallAction::Skipped,
            reason: Some("references path is a symlink (pass --force to replace)".to_owned()),
        });
    }

    if skill_file_exists_any {
        if is_symlink(&skill_path) && !force {
            return Ok(InstallResultEntry {
                path: dir.to_path_buf(),
                agents: labels,
                action: InstallAction::Skipped,
                reason: Some("SKILL.md is a symlink (pass --force to replace)".to_owned()),
            });
        }
        if !is_symlink(&skill_path) {
            let content =
                read_to_string_capped(&skill_path, MAX_SKILL_FILE_BYTES).unwrap_or_default();
            if !is_cowsh_skill_file(&content) && !force {
                return Ok(InstallResultEntry {
                    path: dir.to_path_buf(),
                    agents: labels,
                    action: InstallAction::Skipped,
                    reason: Some(
                        "existing SKILL.md is not `name: cowsh` (pass --force to overwrite)"
                            .to_owned(),
                    ),
                });
            }
        }
    }

    let already_exists = dir.exists() || is_dir_symlink;
    if !is_dir_symlink && skill_exists && skill_matches && ref_exists && ref_matches {
        return Ok(InstallResultEntry {
            path: dir.to_path_buf(),
            agents: labels,
            action: InstallAction::Unchanged,
            reason: if repo_source {
                Some("repo source directory already matches bundled assets".to_owned())
            } else {
                None
            },
        });
    }

    if repo_source && !force {
        return Ok(InstallResultEntry {
            path: dir.to_path_buf(),
            agents: labels,
            action: InstallAction::Skipped,
            reason: Some("protected repo source directory (pass --force to overwrite)".to_owned()),
        });
    }

    if dry_run {
        let action = if already_exists {
            InstallAction::WouldUpdate
        } else {
            InstallAction::WouldCreate
        };
        return Ok(InstallResultEntry {
            path: dir.to_path_buf(),
            agents: labels,
            action,
            reason: if already_exists && !is_dir_symlink {
                Some(outdated_reason(skill_matches, ref_exists, ref_matches))
            } else {
                None
            },
        });
    }

    if is_dir_symlink {
        fs::remove_file(dir)
            .map_err(|e| format!("failed to replace symlink {}: {e}", dir.display()))?;
    }
    let refs_dir = dir.join("references");
    if refs_dir_is_symlink {
        fs::remove_file(&refs_dir)
            .map_err(|e| format!("failed to replace symlink {}: {e}", refs_dir.display()))?;
    }
    fs::create_dir_all(&refs_dir)
        .map_err(|e| format!("failed to create {}: {e}", refs_dir.display()))?;
    if is_symlink(&skill_path) {
        fs::remove_file(&skill_path)
            .map_err(|e| format!("failed to replace symlink {}: {e}", skill_path.display()))?;
    }
    if is_symlink(&ref_path) {
        fs::remove_file(&ref_path)
            .map_err(|e| format!("failed to replace symlink {}: {e}", ref_path.display()))?;
    }
    write_file_atomic(&skill_path, SKILL_MD)
        .map_err(|e| format!("failed to write {}: {e}", skill_path.display()))?;
    write_file_atomic(&ref_path, CLI_AND_MCP_REF_MD)
        .map_err(|e| format!("failed to write {}: {e}", ref_path.display()))?;

    Ok(InstallResultEntry {
        path: dir.to_path_buf(),
        agents: labels,
        action: if already_exists {
            InstallAction::Updated
        } else {
            InstallAction::Created
        },
        reason: None,
    })
}

/// Installs the bundled `cowsh` Agent Skill (`SKILL.md` + `references/cli-and-mcp.md`)
/// into the requested (or auto-detected) AI agent skill directories.
pub fn install(
    agents: &[String],
    global: bool,
    project_dir: Option<&Path>,
    dry_run: bool,
    force: bool,
    json_out: bool,
) -> Result<u8, Box<dyn std::error::Error>> {
    let home = home_dir()?;
    let cwd = resolve_cwd(project_dir)?;
    let results = install_into_detailed(agents, global, &home, &cwd, dry_run, force)?;
    let scope = if global { "global" } else { "project" };
    let skipped_count = results
        .iter()
        .filter(|e| e.action == InstallAction::Skipped)
        .count();

    if json_out {
        let items: Vec<Value> = results
            .iter()
            .map(|e| {
                json!({
                    "path": e.path.display().to_string(),
                    "agents": e.agents,
                    "action": e.action.as_str(),
                    "reason": e.reason,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "scope": scope,
                "dry_run": dry_run,
                "results": items,
                "skipped": skipped_count,
            }))?
        );
        return Ok(if skipped_count > 0 { 1 } else { 0 });
    }

    let verb = if dry_run {
        "Planned `cowsh` Agent Skill install"
    } else {
        "Installed `cowsh` Agent Skill"
    };
    println!(
        "{verb} ({scope} scope) across {} location(s):",
        results.len()
    );
    for entry in &results {
        let marker = match entry.action {
            InstallAction::Created | InstallAction::WouldCreate => "+",
            InstallAction::Updated | InstallAction::WouldUpdate => "~",
            InstallAction::Unchanged => "=",
            InstallAction::Skipped => "!",
        };
        match &entry.reason {
            Some(reason) => println!(
                "  {marker} {} [{}] ({}) — {reason}",
                entry.path.display(),
                entry.action.as_str(),
                entry.agents.join(", ")
            ),
            None => println!(
                "  {marker} {} [{}] ({})",
                entry.path.display(),
                entry.action.as_str(),
                entry.agents.join(", ")
            ),
        }
    }
    if !dry_run
        && results
            .iter()
            .any(|e| matches!(e.action, InstallAction::Created | InstallAction::Updated))
    {
        println!(
            "\nRestart your AI coding agent (or invoke `/cowsh` / `$cowsh`) to load the skill."
        );
        println!(
            "Tip: users with Node.js can also install via `npx skills add suhaibbinyounis/cowsh`."
        );
    }
    Ok(if skipped_count > 0 { 1 } else { 0 })
}

#[cfg(test)]
pub fn install_into(
    agents: &[String],
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> Result<Vec<(PathBuf, Vec<&'static str>)>, String> {
    let entries = install_into_detailed(agents, global, home, project_dir, false, false)?;
    Ok(entries.into_iter().map(|e| (e.path, e.agents)).collect())
}

pub fn install_into_detailed(
    agents: &[String],
    global: bool,
    home: &Path,
    project_dir: &Path,
    dry_run: bool,
    force: bool,
) -> Result<Vec<InstallResultEntry>, String> {
    let targets = resolve_targets(agents, global, home)?;
    let mut grouped: BTreeMap<PathBuf, Vec<&'static str>> = BTreeMap::new();
    for t in targets {
        let dir = target_skill_dir(t, global, home, project_dir);
        grouped.entry(dir).or_default().push(t.display_name);
    }

    let mut results = Vec::new();
    for (dir, labels) in grouped {
        results.push(apply_install_to_dir(
            &dir,
            labels,
            global,
            home,
            project_dir,
            dry_run,
            force,
        )?);
    }
    Ok(results)
}

/// Updates already-installed `cowsh` Agent Skill copies that are outdated.
pub fn update(
    agents: &[String],
    global: bool,
    all_scopes: bool,
    project_dir: Option<&Path>,
    dry_run: bool,
    force: bool,
    json_out: bool,
) -> Result<u8, Box<dyn std::error::Error>> {
    let home = home_dir()?;
    let cwd = resolve_cwd(project_dir)?;
    let scopes: Vec<bool> = if all_scopes {
        vec![true, false]
    } else {
        vec![global]
    };

    let allowed_paths: Option<BTreeSet<(bool, PathBuf)>> = if agents.is_empty() {
        None
    } else {
        let mut set = BTreeSet::new();
        for &is_global in &scopes {
            for t in resolve_targets(agents, is_global, &home)? {
                for dir in target_skill_dirs(t, is_global, &home, &cwd) {
                    set.insert((is_global, dir));
                }
            }
        }
        Some(set)
    };

    let mut all_results: Vec<(&'static str, InstallResultEntry)> = Vec::new();
    for &is_global in &scopes {
        let scope_label = if is_global { "global" } else { "project" };
        for entry in discover_installed(is_global, &home, &cwd) {
            if let Some(ref allowed) = allowed_paths
                && !allowed.contains(&(is_global, entry.path.clone()))
            {
                continue;
            }
            let res = match entry.status {
                SkillStatus::UpToDate => InstallResultEntry {
                    path: entry.path,
                    agents: entry.agents,
                    action: InstallAction::Unchanged,
                    reason: None,
                },
                SkillStatus::Outdated => apply_install_to_dir(
                    &entry.path,
                    entry.agents,
                    is_global,
                    &home,
                    &cwd,
                    dry_run,
                    force,
                )?,
                SkillStatus::Source => {
                    if force {
                        apply_install_to_dir(
                            &entry.path,
                            entry.agents,
                            is_global,
                            &home,
                            &cwd,
                            dry_run,
                            true,
                        )?
                    } else {
                        InstallResultEntry {
                            path: entry.path,
                            agents: entry.agents,
                            action: InstallAction::Skipped,
                            reason: Some(
                                "protected repo source directory (pass --force to overwrite)"
                                    .to_owned(),
                            ),
                        }
                    }
                }
                SkillStatus::Unrecognized | SkillStatus::Symlink => {
                    if force {
                        apply_install_to_dir(
                            &entry.path,
                            entry.agents,
                            is_global,
                            &home,
                            &cwd,
                            dry_run,
                            true,
                        )?
                    } else {
                        InstallResultEntry {
                            path: entry.path,
                            agents: entry.agents,
                            action: InstallAction::Skipped,
                            reason: entry.reason,
                        }
                    }
                }
            };
            all_results.push((scope_label, res));
        }
    }

    let skipped_count = all_results
        .iter()
        .filter(|(_, e)| e.action == InstallAction::Skipped)
        .count();

    if json_out {
        let items: Vec<Value> = all_results
            .iter()
            .map(|(scope, e)| {
                json!({
                    "scope": scope,
                    "path": e.path.display().to_string(),
                    "agents": e.agents,
                    "action": e.action.as_str(),
                    "reason": e.reason,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "dry_run": dry_run,
                "results": items,
                "skipped": skipped_count,
            }))?
        );
        return Ok(if skipped_count > 0 { 1 } else { 0 });
    }

    if all_results.is_empty() {
        let scope_desc = if all_scopes {
            "global or project"
        } else if global {
            "global"
        } else {
            "project"
        };
        println!("No installed `cowsh` Agent Skill found ({scope_desc} scope).");
        return Ok(0);
    }

    let verb = if dry_run {
        "Planned `cowsh` Agent Skill update:"
    } else {
        "Updated `cowsh` Agent Skill:"
    };
    println!("{verb}");
    for (scope, entry) in &all_results {
        let marker = match entry.action {
            InstallAction::Updated | InstallAction::WouldUpdate => "~",
            InstallAction::Created | InstallAction::WouldCreate => "+",
            InstallAction::Unchanged => "=",
            InstallAction::Skipped => "!",
        };
        match &entry.reason {
            Some(reason) => println!(
                "  {marker} [{scope}] {} [{}] ({}) — {reason}",
                entry.path.display(),
                entry.action.as_str(),
                entry.agents.join(", ")
            ),
            None => println!(
                "  {marker} [{scope}] {} [{}] ({})",
                entry.path.display(),
                entry.action.as_str(),
                entry.agents.join(", ")
            ),
        }
    }
    Ok(if skipped_count > 0 { 1 } else { 0 })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledSkillEntry {
    pub path: PathBuf,
    pub agents: Vec<&'static str>,
    pub up_to_date: bool,
    pub status: SkillStatus,
    pub skill_md_matches: bool,
    pub reference_md_matches: bool,
    pub is_repo_source: bool,
    pub reason: Option<String>,
}

pub fn discover_installed(
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> Vec<InstalledSkillEntry> {
    let mut grouped: BTreeMap<PathBuf, Vec<&'static str>> = BTreeMap::new();
    for t in AGENT_TARGETS {
        for dir in target_skill_dirs(t, global, home, project_dir) {
            let is_dir_symlink = is_symlink(&dir);
            let has_skill_file =
                !is_dir_symlink && fs::symlink_metadata(dir.join("SKILL.md")).is_ok();
            if is_dir_symlink || has_skill_file {
                let labels = grouped.entry(dir).or_default();
                if !labels.contains(&t.display_name) {
                    labels.push(t.display_name);
                }
            }
        }
    }

    let base = if global { home } else { project_dir };
    grouped
        .into_iter()
        .map(|(path, agents)| {
            if let Some(sym_ancestor) = find_symlink_ancestor(base, &path) {
                return InstalledSkillEntry {
                    path,
                    agents,
                    up_to_date: false,
                    status: SkillStatus::Symlink,
                    skill_md_matches: false,
                    reference_md_matches: false,
                    is_repo_source: false,
                    reason: Some(format!(
                        "ancestor path `{}` is a symlink",
                        sym_ancestor.display()
                    )),
                };
            }
            if is_symlink(&path) {
                return InstalledSkillEntry {
                    path,
                    agents,
                    up_to_date: false,
                    status: SkillStatus::Symlink,
                    skill_md_matches: false,
                    reference_md_matches: false,
                    is_repo_source: false,
                    reason: Some("target path is a symlink".to_owned()),
                };
            }
            let repo_source = !global && is_repo_source_dir(&path, project_dir);
            let skill_path = path.join("SKILL.md");
            let skill_is_symlink = is_symlink(&skill_path);
            let skill_content = if skill_is_symlink {
                String::new()
            } else {
                read_to_string_capped(&skill_path, MAX_SKILL_FILE_BYTES).unwrap_or_default()
            };
            let is_cowsh = !skill_is_symlink && is_cowsh_skill_file(&skill_content);
            let skill_md_matches = !skill_is_symlink && skill_content == SKILL_MD;
            let (ref_exists, reference_md_matches) =
                file_matches_exact(&path.join("references/cli-and-mcp.md"), CLI_AND_MCP_REF_MD);

            let (status, up_to_date, reason) = if skill_is_symlink {
                (
                    SkillStatus::Symlink,
                    false,
                    Some("SKILL.md is a symlink".to_owned()),
                )
            } else if !is_cowsh {
                (
                    SkillStatus::Unrecognized,
                    false,
                    Some("SKILL.md frontmatter is not `name: cowsh`".to_owned()),
                )
            } else if repo_source {
                let in_sync = skill_md_matches && ref_exists && reference_md_matches;
                let r = if in_sync {
                    Some("repository source directory".to_owned())
                } else {
                    Some(format!(
                        "repository source directory out of sync: {}",
                        outdated_reason(skill_md_matches, ref_exists, reference_md_matches)
                    ))
                };
                (SkillStatus::Source, in_sync, r)
            } else if skill_md_matches && ref_exists && reference_md_matches {
                (SkillStatus::UpToDate, true, None)
            } else {
                (
                    SkillStatus::Outdated,
                    false,
                    Some(outdated_reason(
                        skill_md_matches,
                        ref_exists,
                        reference_md_matches,
                    )),
                )
            };

            let agents = if repo_source {
                vec!["repository source"]
            } else {
                agents
            };
            InstalledSkillEntry {
                path,
                agents,
                up_to_date,
                status,
                skill_md_matches,
                reference_md_matches: ref_exists && reference_md_matches,
                is_repo_source: repo_source,
                reason,
            }
        })
        .collect()
}

fn entry_to_json(scope: &str, entry: &InstalledSkillEntry) -> Value {
    json!({
        "scope": scope,
        "path": entry.path.display().to_string(),
        "agents": entry.agents,
        "status": entry.status.as_str(),
        "up_to_date": entry.up_to_date,
        "skill_md_matches": entry.skill_md_matches,
        "reference_md_matches": entry.reference_md_matches,
        "is_repo_source": entry.is_repo_source,
        "reason": entry.reason,
    })
}

/// Lists installed `cowsh` Agent Skill locations across supported agents.
pub fn list(
    global: bool,
    all_scopes: bool,
    project_dir: Option<&Path>,
    json_out: bool,
) -> io::Result<()> {
    let home = home_dir()?;
    let cwd = resolve_cwd(project_dir)?;
    let detected = detect_global_agents(&home);

    let scopes: Vec<bool> = if all_scopes {
        vec![true, false]
    } else {
        vec![global]
    };

    if json_out {
        let mut entries_json = Vec::new();
        for &is_global in &scopes {
            let scope_label = if is_global { "global" } else { "project" };
            for entry in discover_installed(is_global, &home, &cwd) {
                entries_json.push(entry_to_json(scope_label, &entry));
            }
        }
        let detected_json: Vec<Value> = detected
            .iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "display_name": t.display_name,
                    "global_path": home.join(t.global_rel).display().to_string(),
                    "project_path": cwd.join(t.project_rel).display().to_string(),
                })
            })
            .collect();
        let scope_field = if all_scopes {
            "all"
        } else if global {
            "global"
        } else {
            "project"
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "scope": scope_field,
                "version": env!("CARGO_PKG_VERSION"),
                "entries": entries_json,
                "detected_global_agents": detected_json,
            }))?
        );
        return Ok(());
    }

    let mut printed_any = false;
    for &is_global in &scopes {
        let scope = if is_global { "global" } else { "project" };
        let entries = discover_installed(is_global, &home, &cwd);
        if entries.is_empty() {
            if !all_scopes {
                println!("No `cowsh` Agent Skill installed ({scope} scope).");
                println!(
                    "Install with: cowsh skill install{}",
                    if is_global { " --global" } else { "" }
                );
                if is_global && !detected.is_empty() {
                    let labels: Vec<&str> = detected.iter().map(|t| t.id).collect();
                    println!("Detected global agents: {}", labels.join(", "));
                }
                return Ok(());
            }
            continue;
        }
        printed_any = true;
        println!("Installed `cowsh` Agent Skill ({scope} scope):");
        let hint = build_reinstall_hint(is_global, project_dir);
        for entry in entries {
            let badge = match entry.status {
                SkillStatus::UpToDate => "up-to-date".to_owned(),
                SkillStatus::Outdated => format!("outdated — run `{hint}`"),
                SkillStatus::Source => {
                    if entry.up_to_date {
                        "repo-source, up-to-date".to_owned()
                    } else {
                        "repo-source, out-of-sync".to_owned()
                    }
                }
                SkillStatus::Unrecognized => "unrecognized".to_owned(),
                SkillStatus::Symlink => "symlink".to_owned(),
            };
            match &entry.reason {
                Some(reason) if entry.status != SkillStatus::Source || !entry.up_to_date => {
                    println!(
                        "  - {} [{}] ({}) — {reason}",
                        entry.path.display(),
                        badge,
                        entry.agents.join(", ")
                    );
                }
                _ => {
                    println!(
                        "  - {} [{}] ({})",
                        entry.path.display(),
                        badge,
                        entry.agents.join(", ")
                    );
                }
            }
        }
    }
    if all_scopes && !printed_any {
        println!("No `cowsh` Agent Skill installed (global or project scope).");
        println!("Install with: cowsh skill install --global");
        if !detected.is_empty() {
            let labels: Vec<&str> = detected.iter().map(|t| t.id).collect();
            println!("Detected global agents: {}", labels.join(", "));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveResultEntry {
    pub path: PathBuf,
    pub action: RemoveAction,
    pub reason: Option<String>,
}

/// Removes installed `cowsh` Agent Skill directories.
pub fn remove(
    agents: &[String],
    global: bool,
    project_dir: Option<&Path>,
    dry_run: bool,
    force: bool,
    json_out: bool,
) -> Result<u8, Box<dyn std::error::Error>> {
    let home = home_dir()?;
    let cwd = resolve_cwd(project_dir)?;
    let results = remove_from_detailed(agents, global, &home, &cwd, dry_run, force)?;
    let scope = if global { "global" } else { "project" };
    let skipped_count = results
        .iter()
        .filter(|e| e.action == RemoveAction::Skipped)
        .count();

    if json_out {
        let items: Vec<Value> = results
            .iter()
            .map(|e| {
                json!({
                    "path": e.path.display().to_string(),
                    "action": e.action.as_str(),
                    "reason": e.reason,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "scope": scope,
                "dry_run": dry_run,
                "results": items,
                "skipped": skipped_count,
            }))?
        );
        return Ok(if skipped_count > 0 { 1 } else { 0 });
    }

    if results.is_empty() {
        println!("No matching `cowsh` Agent Skill directories found to remove.");
        return Ok(0);
    }

    for entry in &results {
        match entry.action {
            RemoveAction::Removed => println!("Removed {}", entry.path.display()),
            RemoveAction::WouldRemove => println!("Would remove {}", entry.path.display()),
            RemoveAction::Skipped => {
                let reason = entry.reason.as_deref().unwrap_or("skipped");
                println!("Skipped {} — {reason}", entry.path.display());
            }
        }
    }
    Ok(if skipped_count > 0 { 1 } else { 0 })
}

#[cfg(test)]
pub fn remove_from(
    agents: &[String],
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let entries = remove_from_detailed(agents, global, home, project_dir, false, false)?;
    Ok(entries
        .into_iter()
        .filter(|e| e.action == RemoveAction::Removed)
        .map(|e| e.path)
        .collect())
}

pub fn remove_from_detailed(
    agents: &[String],
    global: bool,
    home: &Path,
    project_dir: &Path,
    dry_run: bool,
    force: bool,
) -> Result<Vec<RemoveResultEntry>, String> {
    let targets: Vec<&'static AgentTarget> = if agents.is_empty() {
        AGENT_TARGETS.iter().collect()
    } else {
        resolve_targets(agents, global, home)?
    };
    let mut dirs: Vec<PathBuf> = targets
        .into_iter()
        .flat_map(|t| target_skill_dirs(t, global, home, project_dir))
        .collect();
    dirs.sort();
    dirs.dedup();

    let base = if global { home } else { project_dir };
    let mut results = Vec::new();
    for dir in dirs {
        if let Some(sym_ancestor) = find_symlink_ancestor(base, &dir) {
            results.push(RemoveResultEntry {
                path: dir,
                action: RemoveAction::Skipped,
                reason: Some(format!(
                    "ancestor path `{}` is a symlink; refusing to remove through symlinked parent",
                    sym_ancestor.display()
                )),
            });
            continue;
        }
        if is_symlink(&dir) {
            if !force {
                results.push(RemoveResultEntry {
                    path: dir,
                    action: RemoveAction::Skipped,
                    reason: Some("target path is a symlink (pass --force to unlink)".to_owned()),
                });
                continue;
            }
            if dry_run {
                results.push(RemoveResultEntry {
                    path: dir,
                    action: RemoveAction::WouldRemove,
                    reason: Some("symlink".to_owned()),
                });
                continue;
            }
            fs::remove_file(&dir)
                .map_err(|e| format!("failed to unlink symlink {}: {e}", dir.display()))?;
            results.push(RemoveResultEntry {
                path: dir,
                action: RemoveAction::Removed,
                reason: Some("unlinked symlink".to_owned()),
            });
            continue;
        }

        let skill_path = dir.join("SKILL.md");
        if fs::symlink_metadata(&skill_path).is_err() {
            continue;
        }

        if is_symlink(&skill_path) {
            if !force {
                results.push(RemoveResultEntry {
                    path: dir,
                    action: RemoveAction::Skipped,
                    reason: Some("SKILL.md is a symlink (pass --force to remove)".to_owned()),
                });
                continue;
            }
        } else {
            let content =
                read_to_string_capped(&skill_path, MAX_SKILL_FILE_BYTES).unwrap_or_default();
            if !is_cowsh_skill_file(&content) && !force {
                results.push(RemoveResultEntry {
                    path: dir,
                    action: RemoveAction::Skipped,
                    reason: Some(
                        "SKILL.md frontmatter is not `name: cowsh` (pass --force to remove)"
                            .to_owned(),
                    ),
                });
                continue;
            }
        }

        if !global && is_repo_source_dir(&dir, project_dir) && !force {
            results.push(RemoveResultEntry {
                path: dir,
                action: RemoveAction::Skipped,
                reason: Some("protected repo source directory (pass --force to remove)".to_owned()),
            });
            continue;
        }

        if dry_run {
            results.push(RemoveResultEntry {
                path: dir,
                action: RemoveAction::WouldRemove,
                reason: None,
            });
            continue;
        }

        let reason = if force {
            fs::remove_dir_all(&dir)
                .map_err(|e| format!("failed to remove {}: {e}", dir.display()))?;
            None
        } else {
            fs::remove_file(&skill_path)
                .map_err(|e| format!("failed to remove {}: {e}", skill_path.display()))?;
            let refs_dir = dir.join("references");
            if !is_symlink(&refs_dir) {
                let ref_path = refs_dir.join("cli-and-mcp.md");
                if let Ok(meta) = fs::symlink_metadata(&ref_path)
                    && meta.file_type().is_file()
                {
                    fs::remove_file(&ref_path)
                        .map_err(|e| format!("failed to remove {}: {e}", ref_path.display()))?;
                }
                let _ = fs::remove_dir(&refs_dir);
            }
            if fs::remove_dir(&dir).is_err() && dir.exists() {
                Some("removed managed files; preserved extra user files in directory".to_owned())
            } else {
                None
            }
        };
        results.push(RemoveResultEntry {
            path: dir,
            action: RemoveAction::Removed,
            reason,
        });
    }
    Ok(results)
}

/// Prints the embedded `SKILL.md`, `references/cli-and-mcp.md`, or both to stdout.
pub fn print(target: SkillPrintTarget) {
    match target {
        SkillPrintTarget::Skill => print!("{SKILL_MD}"),
        SkillPrintTarget::Reference => print!("{CLI_AND_MCP_REF_MD}"),
        SkillPrintTarget::All => {
            print!(
                "<!-- SKILL.md -->\n{SKILL_MD}\n\n<!-- references/cli-and-mcp.md -->\n{CLI_AND_MCP_REF_MD}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cowsh-skill-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn skill_install_list_and_remove_roundtrip() {
        let root = temp_dir("roundtrip");
        let home = root.join("home");
        let proj = root.join("proj");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".cursor")).unwrap();
        fs::create_dir_all(&proj).unwrap();

        // Auto-detect global installs into detected ~/.claude and ~/.cursor only.
        let installed = install_into(&[], true, &home, &proj).unwrap();
        assert_eq!(installed.len(), 2);
        assert!(home.join(".claude/skills/cowsh/SKILL.md").is_file());
        assert!(
            home.join(".claude/skills/cowsh/references/cli-and-mcp.md")
                .is_file()
        );
        assert!(home.join(".cursor/skills/cowsh/SKILL.md").is_file());

        let found = discover_installed(true, &home, &proj);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|e| e.up_to_date));

        // Project install defaults to `.agents/skills/cowsh` (shared universal path).
        let proj_installed = install_into(&[], false, &home, &proj).unwrap();
        assert_eq!(proj_installed.len(), 1);
        assert_eq!(proj_installed[0].0, proj.join(".agents/skills/cowsh"));

        // Remove single agent globally.
        let removed = remove_from(&["claude-code".to_owned()], true, &home, &proj).unwrap();
        assert_eq!(removed.len(), 1);
        assert!(!home.join(".claude/skills/cowsh").exists());
        assert!(home.join(".cursor/skills/cowsh/SKILL.md").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skill_detects_codex_and_antigravity_and_legacy_codex_path() {
        let root = temp_dir("detect-codex-agy");
        let home = root.join("home");
        let proj = root.join("proj");
        fs::create_dir_all(home.join(".codex/skills/cowsh")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
        fs::create_dir_all(&proj).unwrap();
        fs::write(
            home.join(".codex/skills/cowsh/SKILL.md"),
            "---\nname: cowsh\n---\nold\n",
        )
        .unwrap();

        let detected_ids: Vec<&str> = detect_global_agents(&home)
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert!(detected_ids.contains(&"codex"));
        assert!(detected_ids.contains(&"gemini-cli"));
        assert!(detected_ids.contains(&"antigravity"));

        // Legacy ~/.codex/skills/cowsh is discovered as outdated.
        let found = discover_installed(true, &home, &proj);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, home.join(".codex/skills/cowsh"));
        assert_eq!(found[0].status, SkillStatus::Outdated);

        // Removing `codex` cleans up legacy ~/.codex/skills/cowsh too.
        let removed = remove_from(&["codex".to_owned()], true, &home, &proj).unwrap();
        assert_eq!(removed, vec![home.join(".codex/skills/cowsh")]);

        // Install globally writes to canonical ~/.agents/skills/cowsh, ~/.gemini/skills/cowsh,
        // and ~/.gemini/config/skills/cowsh.
        let dry = install_into_detailed(&[], true, &home, &proj, true, false).unwrap();
        assert!(dry.iter().all(|e| e.action == InstallAction::WouldCreate));
        assert!(!home.join(".agents/skills/cowsh").exists());
        assert!(
            dry.iter()
                .any(|e| e.path == home.join(".agents/skills/cowsh"))
        );
        assert!(
            dry.iter()
                .any(|e| e.path == home.join(".gemini/skills/cowsh"))
        );
        assert!(
            dry.iter()
                .any(|e| e.path == home.join(".gemini/config/skills/cowsh"))
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skill_checks_reference_staleness_and_protects_repo_source_and_foreign_skills() {
        let root = temp_dir("safety");
        let home = root.join("home");
        let repo = root.join("cowsh-repo");
        fs::create_dir_all(repo.join("skills/cowsh/references")).unwrap();
        fs::create_dir_all(repo.join("crates/cowsh-cli/assets/skill")).unwrap();
        fs::write(repo.join("skills/cowsh/SKILL.md"), SKILL_MD).unwrap();
        fs::write(
            repo.join("skills/cowsh/references/cli-and-mcp.md"),
            CLI_AND_MCP_REF_MD,
        )
        .unwrap();
        fs::write(
            repo.join("crates/cowsh-cli/assets/skill/SKILL.md"),
            SKILL_MD,
        )
        .unwrap();

        // Repo source directory is labeled Source and protected from remove without --force.
        let found_repo = discover_installed(false, &home, &repo);
        assert_eq!(found_repo.len(), 1);
        assert_eq!(found_repo[0].status, SkillStatus::Source);
        assert!(found_repo[0].is_repo_source);
        assert_eq!(found_repo[0].agents, vec!["repository source"]);

        let rm_repo = remove_from_detailed(&[], false, &home, &repo, false, false).unwrap();
        assert_eq!(rm_repo.len(), 1);
        assert_eq!(rm_repo[0].action, RemoveAction::Skipped);
        assert!(repo.join("skills/cowsh/SKILL.md").is_file());

        // Missing or modified references/cli-and-mcp.md marks an install outdated.
        let proj = root.join("proj");
        fs::create_dir_all(&proj).unwrap();
        install_into(&[], false, &home, &proj).unwrap();
        fs::write(
            proj.join(".agents/skills/cowsh/references/cli-and-mcp.md"),
            "# stale\n",
        )
        .unwrap();
        let found = discover_installed(false, &home, &proj);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].status, SkillStatus::Outdated);
        assert!(found[0].skill_md_matches);
        assert!(!found[0].reference_md_matches);

        // Foreign SKILL.md (not `name: cowsh`) is refused by both install and remove without --force.
        let foreign = proj.join(".claude/skills/cowsh");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(
            foreign.join("SKILL.md"),
            "---\nname: something-else\n---\nkeep me\n",
        )
        .unwrap();
        let inst = install_into_detailed(
            &["claude-code".to_owned()],
            false,
            &home,
            &proj,
            false,
            false,
        )
        .unwrap();
        assert_eq!(inst[0].action, InstallAction::Skipped);
        let rm = remove_from_detailed(
            &["claude-code".to_owned()],
            false,
            &home,
            &proj,
            false,
            false,
        )
        .unwrap();
        assert_eq!(rm[0].action, RemoveAction::Skipped);
        assert!(foreign.join("SKILL.md").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skill_resolves_aliases_and_rejects_unknown_agents() {
        assert_eq!(lookup_agent("claude").unwrap().id, "claude-code");
        assert_eq!(lookup_agent("gemini").unwrap().id, "gemini-cli");
        assert_eq!(lookup_agent("agy").unwrap().id, "antigravity");
        assert_eq!(lookup_agent("copilot").unwrap().id, "github-copilot");
        assert!(lookup_agent("unknown-agent-xyz").is_none());
        assert!(is_cowsh_skill_file(SKILL_MD));
        assert!(is_cowsh_skill_file("---\r\nname: \"cowsh\"\r\n---\r\n"));
        assert!(is_cowsh_skill_file(
            "---\nname: cowsh # inline comment\n---\n"
        ));
        assert!(!is_cowsh_skill_file("---\n  name: cowsh\n---\n"));
        assert!(!is_cowsh_skill_file("---\nname: other\n---\n"));
        assert!(!is_cowsh_skill_file("name: cowsh\n"));
        assert_eq!(
            build_reinstall_hint(false, Some(Path::new("/tmp/my project"))),
            "cowsh skill update --dir '/tmp/my project'"
        );
    }

    #[test]
    fn skill_blocks_symlinked_ancestors_and_preserves_extra_user_files() {
        let root = temp_dir("sym-ancestor");
        let home = root.join("home");
        let proj = root.join("proj");
        let outside = root.join("outside");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(outside.join("skills/cowsh")).unwrap();
        fs::write(outside.join("skills/cowsh/SKILL.md"), SKILL_MD).unwrap();
        std::os::unix::fs::symlink(&outside, proj.join(".claude")).unwrap();

        let inst = install_into_detailed(
            &["claude-code".to_owned()],
            false,
            &home,
            &proj,
            false,
            false,
        )
        .unwrap();
        assert_eq!(inst[0].action, InstallAction::Skipped);

        let rm = remove_from_detailed(
            &["claude-code".to_owned()],
            false,
            &home,
            &proj,
            false,
            true,
        )
        .unwrap();
        assert_eq!(rm[0].action, RemoveAction::Skipped);
        assert!(outside.join("skills/cowsh/SKILL.md").is_file());

        // Removing without --force keeps extra user files inside the skill dir.
        install_into(&["claude-code".to_owned()], true, &home, &proj).unwrap();
        let extra = home.join(".claude/skills/cowsh/notes.txt");
        fs::write(&extra, b"user notes").unwrap();
        let rm_user = remove_from_detailed(
            &["claude-code".to_owned()],
            true,
            &home,
            &proj,
            false,
            false,
        )
        .unwrap();
        assert_eq!(rm_user[0].action, RemoveAction::Removed);
        assert!(extra.is_file());
        assert!(!home.join(".claude/skills/cowsh/SKILL.md").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_skill_assets_match_repo_skills_dir() {
        let repo_skills = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/cowsh");
        if !repo_skills.is_dir() {
            // Skipped when compiled from a standalone published crate tarball.
            return;
        }
        let repo_skill_md = fs::read_to_string(repo_skills.join("SKILL.md")).unwrap();
        let repo_ref_md =
            fs::read_to_string(repo_skills.join("references/cli-and-mcp.md")).unwrap();
        assert_eq!(
            repo_skill_md, SKILL_MD,
            "skills/cowsh/SKILL.md and crates/cowsh-cli/assets/skill/SKILL.md are out of sync"
        );
        assert_eq!(
            repo_ref_md, CLI_AND_MCP_REF_MD,
            "skills/cowsh/references/cli-and-mcp.md and crates/cowsh-cli/assets/skill/references/cli-and-mcp.md are out of sync"
        );
    }

    #[test]
    fn skill_docs_stay_in_sync_with_mcp_schema_and_distro_presets() {
        let defs = crate::mcp::tool_definitions();
        let tools = defs.as_array().expect("tool_definitions must be an array");
        assert!(!tools.is_empty());

        for tool in tools {
            let name = tool["name"].as_str().expect("tool name must be string");
            assert!(
                SKILL_MD.contains(name),
                "MCP tool `{name}` missing from SKILL.md"
            );
            assert!(
                CLI_AND_MCP_REF_MD.contains(name),
                "MCP tool `{name}` missing from references/cli-and-mcp.md"
            );
            if let Some(props) = tool["inputSchema"]["properties"].as_object() {
                for prop in props.keys() {
                    let needle = format!("`{prop}`");
                    assert!(
                        CLI_AND_MCP_REF_MD.contains(&needle),
                        "MCP tool `{name}` property {needle} missing from references/cli-and-mcp.md"
                    );
                }
            }
        }

        for preset in cowsh_sdk::oci::DISTRO_PRESETS {
            let needle = format!("`{}`", preset.name);
            assert!(
                CLI_AND_MCP_REF_MD.contains(&needle),
                "distro preset {needle} missing from references/cli-and-mcp.md"
            );
        }
    }
}
