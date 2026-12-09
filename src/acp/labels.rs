//! Model/effort ordering, display label cleanup, and upstream error classifiers.
//!
//! Note on auth detection: `is_likely_auth_error_message` strips generic J-Code hints such as
//! `"check agy authentication and configuration"` and ignores generic `"token"` words so context-limit
//! failures are not misclassified as expired OAuth credentials.

// Ref: refs/jcode/master/crates/jcode-provider-antigravity-runtime/src/transport.rs ("Check agy authentication and configuration", "ACP subprocess closed stdout", "Restore Antigravity ACP conversation with session/load")
// Ref: refs/jcode/master/crates/jcode-base/src/provider/mod.rs (reasoning effort unsupported messages)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/probe.ts (auth regex, learnedModelOptions)
// Ref: refs/t3code/main/packages/provider-acp/src/server/AcpSessionRuntime.ts (isAcpAuthenticationRequired)

use crate::accounts::discovery::natural_cmp;
use crate::acp::types::{ReasoningOptionInfo, T3ReasoningSpec};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

/// Priority order used when selecting the default effort variant for grouped Antigravity models.
pub const PREFERRED_EFFORT_ORDER: &[&str] = &[
    "medium", "high", "low", "xhigh", "max", "minimal", "xlow", "none", "off",
];

/// Ascending effort-intensity order used when sorting reasoning options in T3 UI dropdowns.
pub const EFFORT_SORT_ORDER: &[&str] = &[
    "none", "off", "minimal", "xlow", "low", "medium", "high", "xhigh", "max",
];

/// ACP `configOptions` identifiers recognized as reasoning/thought-level selectors.
pub const REASONING_OPTION_IDS: &[&str] = &[
    "reasoningEffort",
    "effort",
    "reasoning",
    "reasoning_effort",
    "thinking_level",
    "thought_level",
];

/// Returns `true` if `id` matches one of `REASONING_OPTION_IDS` for reasoning/thought effort selection.
pub fn is_reasoning_option_id(id: &str) -> bool {
    REASONING_OPTION_IDS.contains(&id)
}

/// Expands compact reasoning-effort abbreviations (`"xlow"`, `"xhigh"`, `"med"`) into full UI labels.
pub fn label_abbrev(lower: &str) -> Option<&'static str> {
    match lower {
        "xlow" => Some("Extra Low"),
        "xhigh" => Some("Extra High"),
        "med" => Some("Medium"),
        _ => None,
    }
}

/// Regex splitting trailing Antigravity effort suffixes (`-(none|off|minimal|xlow|low|medium|high|xhigh|max)`).
///
/// Note: `catalog::load_catalog` excludes `gpt-oss-*` slugs (e.g. `gpt-oss-120b-medium`) from
/// effort-variant grouping because `-medium` is part of the upstream model ID rather than a variant.
pub static EFFORT_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.*)-(none|off|minimal|xlow|low|medium|high|xhigh|max)$").expect("valid regex")
});
/// Matches J-Code error messages indicating the selected model rejects `reasoning_effort`.
static UNSUPPORTED_REASONING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)reasoning[\s_-]?effort.*not support|does not support reasoning[\s_-]?effort|reasoning[\s_-]?effort.*unsupported|unsupported.*reasoning[\s_-]?effort|reasoning[\s_-]?effort.*only supported|effort is not supported|effort must be").expect("valid regex")
});
/// Matches generic J-Code Antigravity troubleshooting advice stripped prior to auth classification.
static GENERIC_AGY_HINT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)check\s+agy\s+authentication\s+and\s+configuration").expect("valid regex")
});
/// Matches true authentication/credential/OAuth/401 failures while avoiding bare `"token"` context errors.
static LIKELY_AUTH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:authenticat(?:e|ed|es|ing|ion)|credentials?|log(?:[\s-]+)?in|sign(?:[\s-]+)?in|signed[\s-]+in|unauthenticated|unauthorized|oauth|401|(?:invalid|expired|missing|revoked|auth|access|refresh|oauth)\s+token|token\s+(?:expired|invalid|revoked|missing))\b").expect("valid regex")
});
/// Matches broken stdout/IPC pipe errors emitted when the Antigravity child process exits or respawns.
static BROKEN_PIPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)ACP subprocess closed stdout|broken pipe|EPIPE|os error 32|os error 109|os error 232|pipe is being closed|pipe has been ended|stream closed").expect("valid regex")
});
/// Matches Antigravity ACP `session/load` missing-session errors (JSON-RPC `-32002`).
static SESSION_NOT_FOUND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)session/load[\s\S]*session\s+not\s+found|session\s+not\s+found[\s\S]*-32002")
        .expect("valid regex")
});
/// Matches quota/rate-limit/429/credits-exhausted errors used to offer a manual recovery card.
static QUOTA_RATE_LIMIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:429|resource_exhausted|too many requests)\b|rate[\s_-]?limit|quota|credits?\s+balance\s+is\s+too\s+low|exhausted")
        .expect("valid regex")
});
/// Matches unusable-provider / 403 / no-usable-provider errors alongside `LIKELY_AUTH_RE`.
static PROVIDER_UNAVAILABLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)no\s+tokens/providers\s+left|no\s+usable\s+provider|\bhttp\s+403\b|\bforbidden\b",
    )
    .expect("valid regex")
});
/// Captures the leading lowercase alphabetical family prefix (e.g. `"claude"`, `"gemini"`, `"gpt"`) for sorting.
static FAMILY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-z]+)").expect("valid regex"));
/// Captures the primary `major` and optional `minor` numeric version from a model slug or display
/// name for descending version ordering.
static VER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s\-_a-z])(\d+)(?:[.-](\d{1,3}))?(?:$|[\s\-_a-z\[])").expect("valid regex")
});
/// Splits camelCase token boundaries (e.g. `"extraHigh"` -> `"extra High"`) during title-case formatting.
static CAMEL_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([a-z0-9])([A-Z])").expect("valid regex"));

/// Returns `true` for internal/non-chat J-Code model slugs (`tab_*` autocomplete or `*-image` generators).
pub fn is_excluded_model(model: &str) -> bool {
    model.starts_with("tab_") || model.ends_with("-image")
}

/// Strips any namespace prefix before the final `'/'` (e.g. `"anthropic/claude-4.5"` -> `"claude-4.5"`).
pub fn extract_bare_model_slug(raw_model: &str) -> &str {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() {
        return "";
    }
    trimmed
        .rfind('/')
        .map(|i| &trimmed[i + 1..])
        .unwrap_or(trimmed)
}

/// Normalizes a bare model slug into a cross-provider merge key by folding `'.'` to `'-'` before `':'` or `'['`.
///
/// Tag and context-window suffixes after `':'` or `'['` (such as `:free` or `[1m]`) are preserved verbatim
/// so distinct variants do not collapse together while `claude-sonnet-4.5` and `claude-sonnet-4-5` merge.
pub fn normalize_merge_key(bare_slug: &str) -> String {
    let lower = bare_slug.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return String::new();
    }
    let colon_idx = lower.find(':');
    let bracket_idx = lower.find('[');
    let split_at = match (colon_idx, bracket_idx) {
        (Some(c), Some(b)) => Some(c.min(b)),
        (Some(c), None) => Some(c),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    match split_at {
        None => lower.replace('.', "-"),
        Some(idx) => format!("{}{}", lower[..idx].replace('.', "-"), &lower[idx..]),
    }
}

/// Parsed sort key used by `compare_model_names` to rank models by family, descending version, and simplicity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSortKey {
    /// Leading alphabetic family token (e.g. `"claude"`, `"gemini"`, `"gpt"`), sorted ascending.
    pub family: String,
    /// Parsed major version number (`-1` if absent), sorted descending so newer models appear first.
    pub major: i64,
    /// Parsed minor version number (`0` if major-only, `-1` if unversioned), sorted descending.
    pub minor: i64,
    /// Whitespace, dash, underscore, and bracket segment count, sorted ascending so canonical base
    /// models precede tagged variants.
    pub segment_count: usize,
}

/// Extracts a `ModelSortKey` from `raw_name` (either a raw model slug or a formatted display name
/// containing spaces) for family-first, newest-version-first ordering.
pub fn parse_model_sort_key(raw_name: &str) -> ModelSortKey {
    let lower = raw_name.to_ascii_lowercase();
    let family = FAMILY_RE
        .captures(&lower)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| lower.clone());
    let rest = lower.strip_prefix(&family).unwrap_or(&lower);
    // Unversioned strings get (-1, -1) so they sort below versioned models in the same family.
    let (major, minor) = if let Some(caps) = VER_RE.captures(rest) {
        let maj = caps[1].parse::<i64>().unwrap_or(-1);
        let min = caps
            .get(2)
            .and_then(|m| m.as_str().parse::<i64>().ok())
            .unwrap_or(0);
        (maj, min)
    } else {
        (-1, -1)
    };
    let segment_count = lower
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '['))
        .filter(|s| !s.is_empty())
        .count();
    ModelSortKey {
        family,
        major,
        minor,
        segment_count,
    }
}

/// Orders two model names or slugs by ascending `family`, descending `(major, minor)`, ascending
/// `segment_count`, and `natural_cmp` as a deterministic tie-breaker.
pub fn compare_model_names(a: &str, b: &str) -> std::cmp::Ordering {
    let ka = parse_model_sort_key(a);
    let kb = parse_model_sort_key(b);
    ka.family
        .cmp(&kb.family)
        .then_with(|| kb.major.cmp(&ka.major))
        .then_with(|| kb.minor.cmp(&ka.minor))
        .then_with(|| ka.segment_count.cmp(&kb.segment_count))
        .then_with(|| natural_cmp(a, b))
}

/// Extracts a trailing effort suffix from a raw `<provider>:<model>` or `<provider>/<model>` string.
///
/// Strips any leading provider prefix (`':'` or `'/'`) before applying `EFFORT_SUFFIX_RE`; unlike
/// `catalog::load_catalog`, this does not exempt `gpt-oss-*` slugs, so callers deciding whether
/// to collapse variants should check for `gpt-oss-*` explicitly.
pub fn extract_effort_from_raw_model(raw_value: &str) -> Option<String> {
    let mut bare = raw_value.trim();
    if bare.is_empty() {
        return None;
    }
    let colon_idx = bare.find(':');
    let slash_idx = bare.find('/');
    match (colon_idx, slash_idx) {
        (Some(c), Some(s)) if c < s => bare = &bare[c + 1..],
        (Some(c), None) => bare = &bare[c + 1..],
        (_, Some(s)) => bare = &bare[s + 1..],
        (None, None) => {}
    }
    EFFORT_SUFFIX_RE
        .captures(bare)
        .map(|caps| caps[2].to_ascii_lowercase())
}

/// Matches any of J-Code's unsupported `reasoning_effort` error variants so the proxy can suppress UI failure.
pub fn is_unsupported_reasoning_effort_error(err_obj: &serde_json::Value) -> bool {
    let msg = err_obj
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    UNSUPPORTED_REASONING_RE.is_match(msg)
}

/// Returns `true` when an error message indicates missing/expired authentication after stripping generic `agy` hints.
///
/// Prevents context-limit or rate-limit errors containing `"token"` or `"check agy authentication and
/// configuration"` from keeping error code `-32000` (`JSONRPC_SERVER_ERROR`) and triggering T3 login UI.
pub fn is_likely_auth_error_message(message: &str) -> bool {
    let scrubbed = GENERIC_AGY_HINT_RE.replace_all(message, "");
    LIKELY_AUTH_RE.is_match(&scrubbed)
}

/// Returns `true` if `err_obj` describes a closed stdout/broken-pipe failure from the Antigravity subprocess.
///
/// Used by `proxy` to trigger a single transparent retry of an in-flight prompt after an account switch.
pub fn is_antigravity_broken_pipe_error(err_obj: &serde_json::Value) -> bool {
    if err_obj.is_null() {
        return false;
    }
    let msg = match err_obj.as_str() {
        Some(s) => s.to_string(),
        None => err_obj.to_string(),
    };
    BROKEN_PIPE_RE.is_match(&msg)
}

/// Returns `true` if `err_obj` describes a stale Antigravity ACP `session/load` missing-session error (`-32002`).
///
/// Used by `proxy` to prune an orphaned `antigravity-acp-sessions/*.json` mapping and perform a single
/// transparent retry on the same active account without switching accounts.
pub fn is_antigravity_session_not_found_error(err_obj: &serde_json::Value) -> bool {
    if err_obj.is_null() {
        return false;
    }
    let msg = match err_obj.as_str() {
        Some(s) => s.to_string(),
        None => err_obj.to_string(),
    };
    SESSION_NOT_FOUND_RE.is_match(&msg)
}

/// Returns `true` if `err_obj` describes a quota, credits, or 429 rate-limit error.
///
/// Used strictly to offer a manual user-confirmed recovery card (never automatic switching or retry).
pub fn is_quota_or_rate_limit_error(err_obj: &serde_json::Value) -> bool {
    if err_obj.is_null() {
        return false;
    }
    let msg = match err_obj.as_str() {
        Some(s) => s.to_string(),
        None => err_obj.to_string(),
    };
    QUOTA_RATE_LIMIT_RE.is_match(&msg)
}

/// Returns `true` if `err_obj` describes an unauthenticated, 401/403, or unusable provider error.
///
/// Used strictly to offer a manual user-confirmed recovery card (switch model or disable provider).
pub fn is_provider_auth_or_unavailable_error(err_obj: &serde_json::Value) -> bool {
    if err_obj.is_null() {
        return false;
    }
    let msg = match err_obj.as_str() {
        Some(s) => s.to_string(),
        None => err_obj.to_string(),
    };
    is_likely_auth_error_message(&msg) || PROVIDER_UNAVAILABLE_RE.is_match(&msg)
}

/// Converts kebab-case, snake_case, or camelCase identifiers into space-separated Title Case labels.
///
/// Preserves existing all-uppercase acronyms (e.g. `"API"`, `"AI"`) and expands known effort
/// abbreviations (`"xlow"`, `"xhigh"`, `"med"`).
pub fn to_title_case_label(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    let lower = text.to_ascii_lowercase();
    if let Some(abbr) = label_abbrev(&lower) {
        return abbr.to_string();
    }
    let spaced = CAMEL_SPLIT_RE.replace_all(text, "$1 $2");
    spaced
        .split(|c: char| c == '-' || c == '_' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(|word| {
            let lw = word.to_ascii_lowercase();
            if let Some(abbr) = label_abbrev(&lw) {
                return abbr.to_string();
            }
            if word.len() > 1 && word == word.to_ascii_uppercase() {
                return word.to_string();
            }
            let mut chars = lw.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Formats a reasoning effort option label, applying `label_abbrev` first and falling back to
/// `fallback_name` (when non-empty) or `value` via `to_title_case_label`.
pub fn format_effort_label(value: &str, fallback_name: Option<&str>) -> String {
    let key = value.trim().to_ascii_lowercase();
    if let Some(abbr) = label_abbrev(&key) {
        return abbr.to_string();
    }
    let src = fallback_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(value);
    to_title_case_label(src)
}

/// Deserialized option choice inside a T3 provider cache `optionDescriptors` entry.
#[derive(Deserialize)]
struct T3CacheOption {
    /// Option value identifier (e.g. `"medium"`, `"high"`).
    id: Option<String>,
    /// Optional human-readable label stored in the T3 cache.
    label: Option<String>,
    /// Marks the provider's default option choice when `Some(true)`.
    #[serde(rename = "isDefault")]
    is_default: Option<bool>,
}

/// Deserialized ACP config descriptor inside a T3 provider cache `capabilities.optionDescriptors` array.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3CacheDescriptor {
    /// Config option identifier matched against `REASONING_OPTION_IDS`.
    id: Option<String>,
    /// Descriptor widget kind (`"select"` required for reasoning options).
    #[serde(rename = "type")]
    kind: Option<String>,
    /// Optional semantic role (`"reasoning"`).
    role: Option<String>,
    /// Active option value persisted when the cache snapshot was captured.
    current_value: Option<String>,
    /// Available choices for this select descriptor.
    options: Option<Vec<T3CacheOption>>,
}

/// Deserialized `capabilities` block inside a cached T3 model entry.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3CacheCaps {
    /// List of cached ACP session option descriptors for the model.
    option_descriptors: Option<Vec<T3CacheDescriptor>>,
}

/// Deserialized model entry inside a `<t3_dir>/caches/*.json` provider cache file.
#[derive(Deserialize)]
struct T3CacheModel {
    /// Model slug identifier (case-folded to lowercase as the map key).
    slug: Option<String>,
    /// Cached model capabilities containing `optionDescriptors`.
    capabilities: Option<T3CacheCaps>,
}

/// Top-level JSON structure of a `<t3_dir>/caches/*.json` provider cache file.
#[derive(Deserialize)]
struct T3CacheFile {
    /// Cached models discovered for that T3 provider instance.
    models: Option<Vec<T3CacheModel>>,
}

/// Scans `<t3_dir>/caches/*.json` to build a fallback map of per-model `T3ReasoningSpec`s.
///
/// Deliberately skips `jcode.json`, `acp-auth-*`, and `acp-model-options-*` so only non-J-Code
/// provider capability caches (such as Codex, Claude, or OpenCode) supply reasoning metadata;
/// entries supporting reasoning overwrite earlier `supports: false` entries for the same slug.
pub fn load_t3_model_reasoning_map(t3_dir: &Path) -> HashMap<String, T3ReasoningSpec> {
    let mut map = HashMap::new();
    let caches_dir = t3_dir.join("caches");
    let Ok(entries) = fs::read_dir(&caches_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Exclude J-Code's own cache and ACP registry auth/model-option sidecar files.
        if !name.ends_with(".json")
            || name == "jcode.json"
            || name.starts_with("acp-auth-")
            || name.starts_with("acp-model-options-")
        {
            continue;
        }
        let Ok(content) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<T3CacheFile>(&content) else {
            continue;
        };
        for m in data.models.unwrap_or_default() {
            let Some(raw_slug) = m.slug.filter(|s| !s.is_empty()) else {
                continue;
            };
            let slug = raw_slug.to_ascii_lowercase();
            let descriptors = m
                .capabilities
                .and_then(|c| c.option_descriptors)
                .unwrap_or_default();
            let r_opt = descriptors.into_iter().find(|o| {
                o.kind.as_deref() == Some("select")
                    && (o.role.as_deref() == Some("reasoning")
                        || o.id.as_deref().is_some_and(is_reasoning_option_id))
            });
            if let Some(opt) = r_opt {
                let raw_options = opt.options.unwrap_or_default();
                let mut default_val = raw_options
                    .iter()
                    .find(|o| o.is_default == Some(true))
                    .and_then(|o| o.id.clone())
                    .or(opt.current_value)
                    .unwrap_or_default();
                let levels: Vec<ReasoningOptionInfo> = raw_options
                    .into_iter()
                    .filter_map(|o| {
                        let id = o.id.filter(|s| !s.is_empty())?;
                        let label = format_effort_label(&id, o.label.as_deref());
                        Some(ReasoningOptionInfo { value: id, label })
                    })
                    .collect();
                if default_val.is_empty()
                    && let Some(first) = levels.first()
                {
                    default_val = first.value.clone();
                }
                if !levels.is_empty() {
                    map.insert(
                        slug,
                        T3ReasoningSpec {
                            supports: true,
                            levels,
                            default_value: default_val,
                        },
                    );
                    continue;
                }
            }
            map.entry(slug).or_insert_with(|| T3ReasoningSpec {
                supports: false,
                levels: Vec::new(),
                default_value: String::new(),
            });
        }
    }
    map
}
