use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Embedded open Agent Skill (`SKILL.md`) following the Vercel `skills` / agentskills.io standard.
pub const SKILL_MD: &str = include_str!("../../../skills/cowsh/SKILL.md");

/// Embedded CLI & MCP quick reference bundled alongside `SKILL.md`.
pub const CLI_AND_MCP_REF_MD: &str =
    include_str!("../../../skills/cowsh/references/cli-and-mcp.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentTarget {
    pub id: &'static str,
    pub display_name: &'static str,
    pub project_rel: &'static str,
    pub global_rel: &'static str,
    pub detect_dir: &'static str,
}

/// Supported AI coding agents and their standard Agent Skills directories
/// (aligned with `vercel-labs/skills` / `skills.sh`).
pub const AGENT_TARGETS: &[AgentTarget] = &[
    AgentTarget {
        id: "claude-code",
        display_name: "Claude Code",
        project_rel: ".claude/skills/cowsh",
        global_rel: ".claude/skills/cowsh",
        detect_dir: ".claude",
    },
    AgentTarget {
        id: "codex",
        display_name: "Codex / Cline / Warp / Zed",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".agents/skills/cowsh",
        detect_dir: ".agents",
    },
    AgentTarget {
        id: "cursor",
        display_name: "Cursor",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".cursor/skills/cowsh",
        detect_dir: ".cursor",
    },
    AgentTarget {
        id: "gemini-cli",
        display_name: "Gemini CLI",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".gemini/skills/cowsh",
        detect_dir: ".gemini",
    },
    AgentTarget {
        id: "windsurf",
        display_name: "Windsurf",
        project_rel: ".windsurf/skills/cowsh",
        global_rel: ".codeium/windsurf/skills/cowsh",
        detect_dir: ".codeium/windsurf",
    },
    AgentTarget {
        id: "opencode",
        display_name: "OpenCode",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".config/opencode/skills/cowsh",
        detect_dir: ".config/opencode",
    },
    AgentTarget {
        id: "github-copilot",
        display_name: "GitHub Copilot",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".copilot/skills/cowsh",
        detect_dir: ".copilot",
    },
    AgentTarget {
        id: "openclaw",
        display_name: "OpenClaw",
        project_rel: "skills/cowsh",
        global_rel: ".openclaw/skills/cowsh",
        detect_dir: ".openclaw",
    },
    AgentTarget {
        id: "universal",
        display_name: "Universal (.agents/skills)",
        project_rel: ".agents/skills/cowsh",
        global_rel: ".config/agents/skills/cowsh",
        detect_dir: ".config/agents",
    },
];

pub fn lookup_agent(raw: &str) -> Option<&'static AgentTarget> {
    let norm = raw.trim().to_ascii_lowercase();
    let canonical = match norm.as_str() {
        "claude" | "claude-code" => "claude-code",
        "codex" | "cline" | "warp" | "zed" => "codex",
        "cursor" => "cursor",
        "gemini" | "gemini-cli" => "gemini-cli",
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

fn resolve_targets(
    agents: &[String],
    global: bool,
    home: &Path,
) -> Result<Vec<&'static AgentTarget>, String> {
    if agents.is_empty() {
        if global {
            let detected: Vec<&'static AgentTarget> = AGENT_TARGETS
                .iter()
                .filter(|t| home.join(t.detect_dir).exists())
                .collect();
            if !detected.is_empty() {
                return Ok(detected);
            }
            // Default global fallback when no agent home directory exists yet.
            return Ok(vec![lookup_agent("codex").unwrap()]);
        }
        // Project default: `.agents/skills/cowsh` (shared by Codex, Cursor, Gemini CLI, OpenCode, Copilot, Warp, Zed).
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

fn home_dir() -> io::Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "HOME environment variable is not set",
        )
    })
}

/// Installs the bundled `cowsh` Agent Skill (`SKILL.md` + `references/cli-and-mcp.md`)
/// into the requested (or auto-detected) AI agent skill directories.
pub fn install(
    agents: &[String],
    global: bool,
    project_dir: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = home_dir()?;
    let cwd = match project_dir {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let installed = install_into(agents, global, &home, &cwd)?;
    let scope = if global { "global" } else { "project" };
    println!(
        "Installed `cowsh` Agent Skill ({scope} scope) to {} location(s):",
        installed.len()
    );
    for (path, labels) in &installed {
        println!("  + {} ({})", path.display(), labels.join(", "));
    }
    println!("\nRestart your AI coding agent (or invoke `/cowsh` / `$cowsh`) to load the skill.");
    println!(
        "Tip: users with Node.js can also install via `npx skills add suhaibbinyounis/cowsh`."
    );
    Ok(())
}

pub fn install_into(
    agents: &[String],
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> Result<Vec<(PathBuf, Vec<&'static str>)>, String> {
    let targets = resolve_targets(agents, global, home)?;
    let mut grouped: BTreeMap<PathBuf, Vec<&'static str>> = BTreeMap::new();
    for t in targets {
        let dir = target_skill_dir(t, global, home, project_dir);
        grouped.entry(dir).or_default().push(t.display_name);
    }

    let mut results = Vec::new();
    for (dir, labels) in grouped {
        let refs_dir = dir.join("references");
        fs::create_dir_all(&refs_dir)
            .map_err(|e| format!("failed to create {}: {e}", refs_dir.display()))?;
        fs::write(dir.join("SKILL.md"), SKILL_MD)
            .map_err(|e| format!("failed to write {}/SKILL.md: {e}", dir.display()))?;
        fs::write(refs_dir.join("cli-and-mcp.md"), CLI_AND_MCP_REF_MD).map_err(|e| {
            format!(
                "failed to write {}/references/cli-and-mcp.md: {e}",
                dir.display()
            )
        })?;
        results.push((dir, labels));
    }
    Ok(results)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledSkillEntry {
    pub path: PathBuf,
    pub agents: Vec<&'static str>,
    pub up_to_date: bool,
}

pub fn discover_installed(
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> Vec<InstalledSkillEntry> {
    let mut grouped: BTreeMap<PathBuf, Vec<&'static str>> = BTreeMap::new();
    for t in AGENT_TARGETS {
        let dir = target_skill_dir(t, global, home, project_dir);
        if dir.join("SKILL.md").is_file() {
            grouped.entry(dir).or_default().push(t.display_name);
        }
    }
    grouped
        .into_iter()
        .map(|(path, agents)| {
            let up_to_date = fs::read_to_string(path.join("SKILL.md"))
                .map(|c| c == SKILL_MD)
                .unwrap_or(false);
            InstalledSkillEntry {
                path,
                agents,
                up_to_date,
            }
        })
        .collect()
}

/// Lists installed `cowsh` Agent Skill locations across supported agents.
pub fn list(global: bool, project_dir: Option<&Path>) -> io::Result<()> {
    let home = home_dir()?;
    let cwd = match project_dir {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let scope = if global { "global" } else { "project" };
    let entries = discover_installed(global, &home, &cwd);
    if entries.is_empty() {
        println!("No `cowsh` Agent Skill installed ({scope} scope).");
        println!(
            "Install with: cowsh skill install{}",
            if global { " --global" } else { "" }
        );
        return Ok(());
    }
    println!("Installed `cowsh` Agent Skill ({scope} scope):");
    for entry in entries {
        let status = if entry.up_to_date {
            "up-to-date"
        } else {
            "outdated (re-run `cowsh skill install`)"
        };
        println!(
            "  - {} [{}] ({})",
            entry.path.display(),
            status,
            entry.agents.join(", ")
        );
    }
    Ok(())
}

/// Removes installed `cowsh` Agent Skill directories.
pub fn remove(
    agents: &[String],
    global: bool,
    project_dir: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = home_dir()?;
    let cwd = match project_dir {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let removed = remove_from(agents, global, &home, &cwd)?;
    if removed.is_empty() {
        println!("No matching `cowsh` Agent Skill directories found to remove.");
    } else {
        for path in removed {
            println!("Removed {}", path.display());
        }
    }
    Ok(())
}

pub fn remove_from(
    agents: &[String],
    global: bool,
    home: &Path,
    project_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let targets: Vec<&'static AgentTarget> = if agents.is_empty() {
        AGENT_TARGETS.iter().collect()
    } else {
        resolve_targets(agents, global, home)?
    };
    let mut dirs: Vec<PathBuf> = targets
        .into_iter()
        .map(|t| target_skill_dir(t, global, home, project_dir))
        .collect();
    dirs.sort();
    dirs.dedup();

    let mut removed = Vec::new();
    for dir in dirs {
        if dir.join("SKILL.md").is_file() {
            fs::remove_dir_all(&dir)
                .map_err(|e| format!("failed to remove {}: {e}", dir.display()))?;
            removed.push(dir);
        }
    }
    Ok(removed)
}

/// Prints the embedded `SKILL.md` to stdout.
pub fn print() {
    print!("{SKILL_MD}");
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
    fn skill_resolves_aliases_and_rejects_unknown_agents() {
        assert_eq!(lookup_agent("claude").unwrap().id, "claude-code");
        assert_eq!(lookup_agent("gemini").unwrap().id, "gemini-cli");
        assert_eq!(lookup_agent("copilot").unwrap().id, "github-copilot");
        assert!(lookup_agent("unknown-agent-xyz").is_none());
        assert!(SKILL_MD.starts_with("---\nname: cowsh\n"));
    }
}
