//! Multi-root `$skill` discovery, lenient YAML frontmatter parsing, slash-command normalization,
//! and leading-space-safe prompt rewriting.
//!
//! Search & rewrite rules:
//! - Scans project skill folders, Skillshare, `~/.agents/skills`, `~/.jcode/skills`, and sibling agent roots.
//! - Guarantees non-empty string `description` and bounded `input.hint` on every advertised command.
//! - Rewrites `$skill` references in user text while honoring J-Code's leading-space escape (`" $skill"`).

// Ref: refs/t3code/main/packages/effect-acp/src/_generated/schema-v1.gen.ts (AvailableCommand requires description)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/probe.ts (normalizeAcpRegistryCommands, $ skill prefix, MAX_ID_LENGTH=128, MAX_DESCRIPTION_LENGTH=1024)
// Ref: refs/t3code/main/packages/provider-core/src/server/orchestrationInstructions.ts (t3AcpPromptWithInstructions <user_request>)
// Ref: refs/jcode/master/src/cli/acp.rs (resolve_acp_skill_invocation, leading-space escape)
// Ref: refs/jcode/master/src/cli/acp/session_configuration.rs (BUILTIN_ACP_COMMANDS: model, models, effort)
// Ref: refs/jcode/master/crates/jcode-base/src/skill.rs (parse_frontmatter_lenient)

use crate::acp::types::{DiscoveredSkill, T3_ACP_MAX_DESCRIPTION_LENGTH, T3_ACP_MAX_ID_LENGTH};
use crate::core::paths::AppPaths;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Relative subdirectories scanned under a workspace root for project-scoped skills and commands.
///
/// Ordered from J-Code and shared `.agents` locations down through sibling coding agents so
/// project-specific overrides take precedence over global directories.
pub const PROJECT_SKILL_SUBDIRS: &[&[&str]] = &[
    &[".jcode", "skills"],
    &[".agents", "skills"],
    &[".claude", "skills"],
    &[".claude", "commands"],
    &[".codex", "skills"],
    &[".gemini", "skills"],
    &[".cursor", "skills"],
    &[".opencode", "skills"],
];

/// Built-in ACP and proxy-intercepted slash command names kept un-prefixed (without leading `$`).
///
/// Combines real `jcode acp` built-ins (`model`, `models`, `effort`) with local proxy slash
/// commands (`ag`, `usage`, `tokens`, `close`, `status`, etc.); all other discovered commands
/// are normalized with a `$` prefix for T3 Code's skill menu.
pub const BUILTIN_SLASH_COMMANDS: &[&str] = &[
    "ag",
    "usage",
    "tokens",
    "close",
    "status",
    "help",
    "reload",
    "clear",
    "skills",
    "provider",
    "experiments",
    "auth",
    "doctor",
    "mcp",
    "version",
    "model",
    "models",
    "effort",
    "swarm",
    "compact",
    "memory",
];

/// Returns `true` if `name` matches one of `BUILTIN_SLASH_COMMANDS` (case-insensitive).
pub fn is_builtin_slash_command(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    BUILTIN_SLASH_COMMANDS.contains(&lower.as_str())
}

/// Optional input placeholder displayed next to a slash or `$skill` command in T3 Code's palette.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandInputHint {
    /// Short argument usage hint (truncated to `T3_ACP_MAX_DESCRIPTION_LENGTH` during normalization).
    pub hint: String,
}

/// Descriptor serialized into ACP `available_commands_update` notifications for T3 Code.
///
/// Every command emitted to T3 Code must carry a non-empty `description` string because
/// `effect-acp`'s schema drops the entire notification if `description` is omitted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvailableCommand {
    /// Command identifier without leading `/` (or prefixed with `$` for non-builtin skills).
    pub name: String,
    /// Non-empty human-readable description shown in T3 Code's command autocomplete menu.
    pub description: String,
    /// Optional argument hint object `{ hint }`; omitted when the command takes no arguments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<CommandInputHint>,
}

/// Builds the `AvailableCommand` descriptor for the proxy's local `/ag` Antigravity account command.
pub fn ag_command() -> AvailableCommand {
    AvailableCommand {
        name: "ag".to_string(),
        description: "List or switch Google Antigravity accounts".to_string(),
        input: Some(CommandInputHint {
            hint: "list | --live | <alias|email|number|jcode> | sync".to_string(),
        }),
    }
}

/// Builds the `AvailableCommand` descriptor for the proxy's local `/usage` provider quota command.
pub fn usage_command() -> AvailableCommand {
    AvailableCommand {
        name: "usage".to_string(),
        description: "Show live usage limits for the active provider or all providers".to_string(),
        input: Some(CommandInputHint {
            hint: "[all | <provider>]".to_string(),
        }),
    }
}

/// Returns the `/experiments` slash command descriptor (advertised only when experiments are active).
pub fn experiments_command() -> AvailableCommand {
    AvailableCommand {
        name: "experiments".to_string(),
        description: "Inspect or toggle experimental T3 integrations".to_string(),
        input: Some(CommandInputHint {
            hint: "[status | enable <flag> | disable <flag>]".to_string(),
        }),
    }
}

/// Builds the remaining local and J-Code-assisted slash command descriptors advertised to T3 Code.
///
/// Local commands are answered directly by the proxy without starting a model turn,
/// while `/swarm`, `/compact`, and `/memory` are forwarded to J-Code.
pub fn extra_slash_commands() -> Vec<AvailableCommand> {
    let specs: &[(&str, &str, Option<&str>)] = &[
        (
            "status",
            "Show active session status, model, effort, account, and skills count",
            None,
        ),
        (
            "help",
            "Show available J-Code slash commands and $skill usage",
            None,
        ),
        (
            "reload",
            "Rescan project and global skills and refresh T3 Code commands",
            None,
        ),
        (
            "clear",
            "Clear J-Code and T3 model caches and reload models",
            Some("[models | cache]"),
        ),
        (
            "skills",
            "List discovered skills for the active workspace",
            Some("[project | all | <filter>]"),
        ),
        (
            "provider",
            "Inspect or configure exposed J-Code providers",
            Some("[list | enable <id> | disable <id> | only <ids> | reset]"),
        ),
        (
            "swarm",
            "Check jcode swarm status or parallelize a task",
            Some("status | <task to parallelize>"),
        ),
        (
            "compact",
            "Summarize and compact the current jcode session context",
            None,
        ),
        (
            "memory",
            "Search, list, or save notes in jcode memory",
            Some("[search <query> | list | save <note>]"),
        ),
        (
            "auth",
            "Show jcode authentication status across providers",
            None,
        ),
        (
            "doctor",
            "Run jcode auth and provider health diagnostics",
            None,
        ),
        ("mcp", "List configured jcode MCP servers", None),
        (
            "version",
            "Show t3code-jcode-acp and jcode CLI versions",
            None,
        ),
        (
            "tokens",
            "Toggle per-turn token summary footer",
            Some("on | off | status"),
        ),
        (
            "close",
            "Close this J-Code process tree to free RAM (next message resumes)",
            None,
        ),
    ];

    specs
        .iter()
        .map(|(name, desc, hint)| AvailableCommand {
            name: (*name).to_string(),
            description: (*desc).to_string(),
            input: hint.map(|h| CommandInputHint {
                hint: h.to_string(),
            }),
        })
        .collect()
}

/// Returns the ordered list of candidate skill directories underneath `cwd`.
///
/// Returns an empty vector when `cwd` is empty so global-only sessions skip relative lookups.
pub fn get_project_skill_roots(cwd: &str) -> Vec<PathBuf> {
    if cwd.is_empty() {
        return Vec::new();
    }
    let base = Path::new(cwd);
    PROJECT_SKILL_SUBDIRS
        .iter()
        .map(|parts| {
            let mut p = base.to_path_buf();
            for part in *parts {
                p.push(part);
            }
            p
        })
        .collect()
}

/// Returns all skill discovery directories ordered by precedence and deduplicated.
///
/// Order:
/// 1. Workspace roots from `get_project_skill_roots(session_cwd)`.
/// 2. `<jcode_dir>/skills`, `~/.agents/skills`, `~/.claude/skills`, `~/.claude/commands`.
/// 3. Skillshare shared skills (`%APPDATA%/skillshare/skills` on Windows;
///    `~/.config/skillshare/skills` and `~/.local/share/skillshare/skills` on POSIX).
pub fn get_skill_search_roots(session_cwd: &str, paths: &AppPaths) -> Vec<PathBuf> {
    let mut roots = get_project_skill_roots(session_cwd);
    roots.push(paths.jcode_dir.join("skills"));
    roots.push(paths.home_dir.join(".agents").join("skills"));
    roots.push(paths.home_dir.join(".claude").join("skills"));
    roots.push(paths.home_dir.join(".claude").join("commands"));
    if cfg!(windows) {
        roots.push(paths.appdata.join("skillshare").join("skills"));
    } else {
        roots.push(
            paths
                .home_dir
                .join(".config")
                .join("skillshare")
                .join("skills"),
        );
        roots.push(
            paths
                .home_dir
                .join(".local")
                .join("share")
                .join("skillshare")
                .join("skills"),
        );
    }
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for r in roots {
        if seen.insert(r.clone()) {
            unique.push(r);
        }
    }
    unique
}

/// Captures a leading YAML frontmatter block fenced by `---` lines.
static FRONTMATTER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^---\r?\n([\s\S]*?)\r?\n---").expect("valid regex"));
/// Matches a `$skill` token at byte 0 of a user message (`$name [rest]`).
///
/// Deliberately does not consume leading whitespace so `" $skill"` honors ACP's literal leading-space escape.
static LEADING_DOLLAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\$([a-zA-Z0-9][a-zA-Z0-9_-]*)(?:\s+([\s\S]*))?$").expect("valid regex")
});
/// Matches inline `$skill` references preceded by start-of-string or whitespace and followed by whitespace or punctuation.
static INLINE_DOLLAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|\s)\$([a-zA-Z0-9][a-zA-Z0-9_-]*)(?:$|\s|[.,!?:;])").expect("valid regex")
});
/// Extracts the inner user body wrapped inside T3 Code's `<user_request>...</user_request>` instruction envelope.
static USER_REQ_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(<user_request>\r?\n?)([\s\S]*?)(\r?\n?</user_request>)").expect("valid regex")
});

/// Strips matching outer single or double quotes around a trimmed frontmatter value.
fn unquote_frontmatter_value(value: &str) -> String {
    let v = value.trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        return v[1..v.len() - 1].to_string();
    }
    v.to_string()
}

/// Parses a top-level `key: rest` frontmatter header line, rejecting indented, comment, or list lines.
fn parse_top_level_frontmatter_key(line: &str) -> Option<(&str, &str)> {
    if line.starts_with([' ', '\t', '#', '-']) {
        return None;
    }
    let (key, rest) = line.split_once(':')?;
    let valid = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    (valid && (rest.is_empty() || rest.starts_with([' ', '\t']))).then_some((key, rest))
}

// Ref: refs/jcode/master/crates/jcode-base/src/skill.rs (parse_frontmatter_lenient)
/// Leniently parses `SKILL.md` YAML frontmatter, supporting indented, `>`, and `|` multiline scalars.
///
/// Groups continuation lines beneath their top-level `key:` header, folds non-empty lines with
/// single spaces, strips outer quotes, and ignores unreadable files or missing frontmatter fences.
pub fn parse_skill_frontmatter(skill_file_path: &Path) -> HashMap<String, String> {
    let mut fm = HashMap::new();
    let Ok(raw) = fs::read_to_string(skill_file_path) else {
        return fm;
    };
    let Some(caps) = FRONTMATTER_RE.captures(&raw) else {
        return fm;
    };
    let mut entries: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in caps[1].lines() {
        let line = line.trim_end_matches('\r');
        if let Some((key, rest)) = parse_top_level_frontmatter_key(line) {
            entries.push((key, vec![rest]));
        } else if let Some((_, lines)) = entries.last_mut() {
            lines.push(line);
        }
    }
    for (key, lines) in entries {
        let first = lines[0].trim();
        let head = if first.starts_with(['>', '|']) {
            ""
        } else {
            first
        };
        let joined = std::iter::once(head)
            .chain(lines[1..].iter().map(|line| line.trim()))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let val = unquote_frontmatter_value(&joined);
        if !val.is_empty() {
            fm.insert(key.to_string(), val);
        }
    }
    fm
}

/// Truncates `s` to at most `max` Unicode scalar values without splitting UTF-8 codepoints.
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Walks `roots` in precedence order to discover unique `DiscoveredSkill` definitions.
///
/// Supports direct `<root>/<skill>/SKILL.md`, one nested group level
/// `<root>/<group>/<skill>/SKILL.md`, and `.md` command files inside directories named `commands`.
/// Deduplicates case-insensitively on the resolved skill name so earlier roots take priority.
pub fn discover_skills_in_roots(roots: &[PathBuf]) -> Vec<DiscoveredSkill> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    let mut add_skill_file = |skill_file: &Path, fallback_name: &str| {
        if !skill_file.exists() {
            return;
        }
        let fm = parse_skill_frontmatter(skill_file);
        let name = fm
            .get("name")
            .map(String::as_str)
            .unwrap_or(fallback_name)
            .trim()
            .to_string();
        if name.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
            return;
        }
        found.push(DiscoveredSkill {
            name,
            description: fm
                .get("description")
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            path: skill_file.to_string_lossy().into_owned(),
        });
    };

    for root in roots {
        if !root.exists() {
            continue;
        }
        let is_commands_dir = root
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("commands"));
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let entry_name = entry.file_name().to_string_lossy().into_owned();
            if is_commands_dir && ft.is_file() && entry_name.to_ascii_lowercase().ends_with(".md") {
                let fallback = entry_name[..entry_name.len() - 3].to_string();
                add_skill_file(&entry.path(), &fallback);
                continue;
            }
            if !ft.is_dir() && !ft.is_symlink() {
                continue;
            }
            let direct_file = entry.path().join("SKILL.md");
            if direct_file.exists() {
                add_skill_file(&direct_file, &entry_name);
                continue;
            }
            if let Ok(subs) = fs::read_dir(entry.path()) {
                for sub in subs.flatten() {
                    let Ok(sft) = sub.file_type() else {
                        continue;
                    };
                    let sub_name = sub.file_name().to_string_lossy().into_owned();
                    if is_commands_dir
                        && sft.is_file()
                        && sub_name.to_ascii_lowercase().ends_with(".md")
                    {
                        let fallback = sub_name[..sub_name.len() - 3].to_string();
                        add_skill_file(&sub.path(), &fallback);
                        continue;
                    }
                    if !sft.is_dir() && !sft.is_symlink() {
                        continue;
                    }
                    add_skill_file(&sub.path().join("SKILL.md"), &sub_name);
                }
            }
        }
    }
    found
}

/// Resolves the first matching `SKILL.md` or `commands/<name>.md` path for `skill_name`.
///
/// Searches `get_skill_search_roots(session_cwd, paths)` in priority order, checking exact
/// direct paths, case-insensitive directory/file matches, and one nested subdirectory level.
pub fn find_skill_file_path(
    skill_name: &str,
    session_cwd: &str,
    paths: &AppPaths,
) -> Option<String> {
    let roots = get_skill_search_roots(session_cwd, paths);
    let target = skill_name.to_ascii_lowercase();
    for root in roots {
        if !root.exists() {
            continue;
        }
        let is_commands_dir = root
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("commands"));
        let direct = root.join(skill_name).join("SKILL.md");
        if direct.exists() {
            return Some(direct.to_string_lossy().into_owned());
        }
        if is_commands_dir {
            let direct_md = root.join(format!("{skill_name}.md"));
            if direct_md.exists() {
                return Some(direct_md.to_string_lossy().into_owned());
            }
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let entry_name = entry.file_name().to_string_lossy().into_owned();
            if is_commands_dir
                && ft.is_file()
                && entry_name.eq_ignore_ascii_case(&format!("{target}.md"))
            {
                return Some(entry.path().to_string_lossy().into_owned());
            }
            if !ft.is_dir() && !ft.is_symlink() {
                continue;
            }
            if entry_name.eq_ignore_ascii_case(&target) {
                let p = entry.path().join("SKILL.md");
                if p.exists() {
                    return Some(p.to_string_lossy().into_owned());
                }
            }
            let nested = entry.path().join(skill_name).join("SKILL.md");
            if nested.exists() {
                return Some(nested.to_string_lossy().into_owned());
            }
            if is_commands_dir {
                let nested_md = entry.path().join(format!("{skill_name}.md"));
                if nested_md.exists() {
                    return Some(nested_md.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

/// Normalizes J-Code's `available_commands_update` list and injects proxy + discovered commands.
///
/// Normalization rules:
/// - Built-in commands (`is_builtin_slash_command`) keep plain names, while all other commands
///   are prefixed with `$` and drop any entry exceeding `T3_ACP_MAX_ID_LENGTH` (`128`).
/// - Guarantees a non-empty `description` string on every command (appending the resolved skill
///   file path when found) and truncates `description` and `input.hint` to
///   `T3_ACP_MAX_DESCRIPTION_LENGTH` (`1024`).
/// - Appends newly discovered skills from project/global roots, prepends local proxy commands
///   (`ag_command`, `usage_command`, `extra_slash_commands`), and records bare names into `known_commands`.
pub fn build_normalized_available_commands(
    raw_commands: Option<&[Value]>,
    known_commands: &mut HashSet<String>,
    session_cwd: &str,
    paths: &AppPaths,
    include_experiments: bool,
    include_project_skills: bool,
) -> Vec<Value> {
    let existing = raw_commands.unwrap_or(&[]);
    let mut normalized: Vec<Value> = Vec::with_capacity(existing.len());

    let discovery_cwd = if include_project_skills {
        session_cwd
    } else {
        ""
    };
    let discovered_skills = discover_skills_in_roots(&get_skill_search_roots(discovery_cwd, paths));
    let skill_path_by_lower: HashMap<String, &str> = discovered_skills
        .iter()
        .map(|s| (s.name.trim().to_ascii_lowercase(), s.path.as_str()))
        .collect();

    // When T3 handles per-workspace skills via `snapshotForCwd` (experiments mode), keep
    // project-only skills out of the global `available_commands_update` list so they cannot
    // leak across projects, while still recording them in `known_commands` for prompt rewrites.
    let project_only_names: HashSet<String> = if !include_project_skills && !session_cwd.is_empty()
    {
        let mut proj_only = HashSet::new();
        for s in discover_skills_in_roots(&get_project_skill_roots(session_cwd)) {
            let trimmed = s.name.trim();
            if trimmed.is_empty() {
                continue;
            }
            known_commands.insert(trimmed.to_string());
            let lower = trimmed.to_ascii_lowercase();
            known_commands.insert(lower.clone());
            if !skill_path_by_lower.contains_key(&lower) {
                proj_only.insert(lower);
            }
        }
        proj_only
    } else {
        HashSet::new()
    };

    for c in existing {
        let Some(obj) = c.as_object() else {
            continue;
        };
        let Some(raw_name) = obj
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let bare = raw_name.strip_prefix('$').unwrap_or(raw_name).trim();
        if bare.is_empty() {
            continue;
        }
        let final_name = if !is_builtin_slash_command(bare) {
            format!("${bare}")
        } else {
            bare.to_string()
        };
        if final_name.len() > T3_ACP_MAX_ID_LENGTH {
            continue;
        }
        known_commands.insert(bare.to_string());
        known_commands.insert(bare.to_ascii_lowercase());
        if !is_builtin_slash_command(bare)
            && project_only_names.contains(&bare.to_ascii_lowercase())
        {
            continue;
        }

        let mut next = obj.clone();
        let base_desc = obj
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let desc = if !is_builtin_slash_command(bare) {
            match skill_path_by_lower.get(&bare.to_ascii_lowercase()).copied() {
                Some(sp) if !base_desc.is_empty() => format!("{base_desc} ({sp})"),
                Some(sp) => sp.to_string(),
                None => base_desc.to_string(),
            }
        } else {
            base_desc.to_string()
        };
        next.insert("name".to_string(), Value::String(final_name));
        // Always emit string description; omitting it causes effect-acp to drop the whole notification.
        next.insert(
            "description".to_string(),
            Value::String(truncate_chars(&desc, T3_ACP_MAX_DESCRIPTION_LENGTH)),
        );
        match next
            .get("input")
            .and_then(|v| v.get("hint"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|h| truncate_chars(h, T3_ACP_MAX_DESCRIPTION_LENGTH))
        {
            Some(hint) => {
                next.insert("input".to_string(), json!({ "hint": hint }));
            }
            None => {
                next.remove("input");
            }
        }
        normalized.push(Value::Object(next));
    }

    let mut existing_names: HashSet<String> = normalized
        .iter()
        .filter_map(|v| {
            v.get("name")
                .and_then(|n| n.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase())
        })
        .collect();

    // Record all discovered skills not already advertised by the J-Code subprocess.
    for discovered in discovered_skills {
        let dollar_name = format!("${}", discovered.name.trim());
        if dollar_name.len() > T3_ACP_MAX_ID_LENGTH
            || existing_names.contains(&dollar_name.to_ascii_lowercase())
            || existing_names.contains(&discovered.name.to_ascii_lowercase())
        {
            continue;
        }
        known_commands.insert(discovered.name.clone());
        known_commands.insert(discovered.name.to_ascii_lowercase());
        existing_names.insert(dollar_name.to_ascii_lowercase());
        let desc = if discovered.description.is_empty() {
            discovered.path
        } else {
            format!("{} ({})", discovered.description, discovered.path)
        };
        normalized.push(json!({
            "name": dollar_name,
            "description": truncate_chars(&desc, T3_ACP_MAX_DESCRIPTION_LENGTH),
            "input": { "hint": "request for this skill (optional)" }
        }));
    }

    // Prepend local proxy slash commands (`ag`, `usage`, `status`, etc.) unless already present.
    let mut injected = Vec::new();
    let mut all_local = vec![ag_command(), usage_command()];
    all_local.extend(extra_slash_commands());
    if include_experiments {
        all_local.push(experiments_command());
    }
    for cmd in all_local {
        if !existing_names.contains(&cmd.name.to_ascii_lowercase())
            && let Ok(val) = serde_json::to_value(cmd)
        {
            injected.push(val);
        }
    }
    injected.extend(normalized);
    injected
}

/// Classification of a `$name` token resolved from a user prompt.
enum ResolvedSkillKind {
    /// Matches a built-in slash command (`BUILTIN_SLASH_COMMANDS`); rewritten to `/<name>`.
    Builtin(String),
    /// Matches an on-disk skill file or a command registered in `known_commands`.
    Skill {
        /// Original command/skill name token after `$`.
        name: String,
        /// Filesystem path to `SKILL.md` / `.md` if resolved on disk.
        skill_path: Option<String>,
    },
}

/// Resolves a `$name` token against built-in slash commands, on-disk skill roots, and `known_commands`.
fn resolve_skill(
    name: &str,
    known_commands: &HashSet<String>,
    session_cwd: &str,
    paths: &AppPaths,
) -> Option<ResolvedSkillKind> {
    let lower = name.to_ascii_lowercase();
    if is_builtin_slash_command(&lower) {
        return Some(ResolvedSkillKind::Builtin(name.to_string()));
    }
    let skill_path = find_skill_file_path(name, session_cwd, paths);
    if skill_path.is_some() || known_commands.contains(name) || known_commands.contains(&lower) {
        return Some(ResolvedSkillKind::Skill {
            name: name.to_string(),
            skill_path,
        });
    }
    None
}

/// Rewrites `$skill` and `$builtin` invocations inside a single user-message segment.
///
/// Honors J-Code's leading-space escape (`" $skill"` passes through untouched). Otherwise:
/// - A leading `$name [rest]` rewrites built-ins to `"/<name> [rest]"` and skills to an explicit
///   instruction directing J-Code to load and run the skill (with file path hint when found).
/// - Inline `$name` tokens rewrite built-ins to `"/<name>"` and skills to `"Load and use skill ..."`,
///   leaving preceding whitespace and trailing delimiters intact.
pub fn rewrite_user_message_dollar_skills(
    segment: &str,
    known_commands: &HashSet<String>,
    session_cwd: &str,
    paths: &AppPaths,
) -> String {
    if !segment.contains('$') {
        return segment.to_string();
    }
    // Ref: refs/jcode/master/src/cli/acp.rs (leading-space escape: `" $skill"` sends literal prompt text)
    if segment.starts_with(char::is_whitespace) && segment.trim_start().starts_with('$') {
        return segment.to_string();
    }
    if let Some(caps) = LEADING_DOLLAR_RE.captures(segment) {
        let name = &caps[1];
        if let Some(resolved) = resolve_skill(name, known_commands, session_cwd, paths) {
            let rest = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            return match resolved {
                ResolvedSkillKind::Builtin(b) => {
                    if rest.is_empty() {
                        format!("/{b}")
                    } else {
                        format!("/{b} {rest}")
                    }
                }
                ResolvedSkillKind::Skill { name, skill_path } => {
                    let path_hint = skill_path
                        .map(|p| format!(" (from {p})"))
                        .unwrap_or_default();
                    if rest.is_empty() {
                        format!(
                            "Load and run the \"{name}\" skill{path_hint} via skill_manage (or read its SKILL.md) now."
                        )
                    } else {
                        format!(
                            "Load and use the \"{name}\" skill{path_hint} via skill_manage (or read its SKILL.md) for this request:\n{rest}"
                        )
                    }
                }
            };
        }
    }

    // Inline occurrences (preserving trailing delimiter, unlike JS lookahead)
    let mut out = String::with_capacity(segment.len());
    let mut last_idx = 0usize;
    for caps in INLINE_DOLLAR_RE.captures_iter(segment) {
        let m = caps.get(0).unwrap();
        let pre = &caps[1];
        let name = &caps[2];
        let end_of_name = caps.get(2).unwrap().end();
        let trailing = &segment[end_of_name..m.end()];
        out.push_str(&segment[last_idx..m.start()]);
        match resolve_skill(name, known_commands, session_cwd, paths) {
            None => out.push_str(m.as_str()),
            Some(ResolvedSkillKind::Builtin(b)) => {
                out.push_str(pre);
                out.push('/');
                out.push_str(&b);
                out.push_str(trailing);
            }
            Some(ResolvedSkillKind::Skill { name, skill_path }) => {
                let path_hint = skill_path
                    .map(|p| format!(" (from {p})"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "{pre}Load and use skill \"{name}\"{path_hint}{trailing}"
                ));
            }
        }
        last_idx = m.end();
    }
    out.push_str(&segment[last_idx..]);
    out
}

/// Rewrites `$skill` references inside prompt text while preserving T3 orchestration wrappers.
///
/// When `<user_request>...</user_request>` is present, only the inner user section (and only text
/// after `\nUser message:\n` if a handoff header is present) is rewritten so system instructions
/// outside the user message remain unmodified.
pub fn rewrite_dollar_skills_in_text(
    text: &str,
    known_commands: &HashSet<String>,
    session_cwd: &str,
    paths: &AppPaths,
) -> String {
    if !text.contains('$') {
        return text.to_string();
    }
    if let Some(caps) = USER_REQ_RE.captures(text) {
        let open_tag = &caps[1];
        let body = &caps[2];
        let close_tag = &caps[3];
        let handoff_marker = "\nUser message:\n";
        let next_body = if let Some(marker_idx) = body.rfind(handoff_marker) {
            let split = marker_idx + handoff_marker.len();
            let before = &body[..split];
            let user_msg = &body[split..];
            format!(
                "{before}{}",
                rewrite_user_message_dollar_skills(user_msg, known_commands, session_cwd, paths)
            )
        } else {
            rewrite_user_message_dollar_skills(body, known_commands, session_cwd, paths)
        };
        if next_body == body {
            return text.to_string();
        }
        let whole = caps.get(0).unwrap();
        let mut res = String::with_capacity(text.len() + 64);
        res.push_str(&text[..whole.start()]);
        res.push_str(open_tag);
        res.push_str(&next_body);
        res.push_str(close_tag);
        res.push_str(&text[whole.end()..]);
        return res;
    }
    rewrite_user_message_dollar_skills(text, known_commands, session_cwd, paths)
}

/// Rewrites all `"type": "text"` blocks inside a `session/prompt` JSON-RPC request via
/// `rewrite_dollar_skills_in_text`, returning a cloned value only when at least one block changed.
pub fn rewrite_prompt_dollar_skills(
    msg: &Value,
    known_commands: &HashSet<String>,
    session_cwd: &str,
    paths: &AppPaths,
) -> Value {
    if msg.get("method").and_then(|v| v.as_str()) != Some("session/prompt") {
        return msg.clone();
    }
    let Some(params) = msg.get("params").and_then(|v| v.as_object()) else {
        return msg.clone();
    };
    let Some(prompt_arr) = params.get("prompt").and_then(|v| v.as_array()) else {
        return msg.clone();
    };
    let mut changed = false;
    let next_prompt: Vec<Value> = prompt_arr
        .iter()
        .map(|block| {
            let Some(obj) = block.as_object() else {
                return block.clone();
            };
            if obj.get("type").and_then(|v| v.as_str()) != Some("text") {
                return block.clone();
            }
            let Some(text) = obj.get("text").and_then(|v| v.as_str()) else {
                return block.clone();
            };
            let next_text = rewrite_dollar_skills_in_text(text, known_commands, session_cwd, paths);
            if next_text != text {
                changed = true;
                let mut copy = obj.clone();
                copy.insert("text".to_string(), Value::String(next_text));
                Value::Object(copy)
            } else {
                block.clone()
            }
        })
        .collect();

    if !changed {
        return msg.clone();
    }
    let mut next_msg = msg.clone();
    if let Some(p) = next_msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        p.insert("prompt".to_string(), Value::Array(next_prompt));
    }
    next_msg
}
