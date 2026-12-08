//! Builtin and live J-Code provider registry (`55+` providers), alias resolution
//! (`moonshot` -> `moonshotai`), enabled/disabled filtering, display labels, and `/usage` heading matchers.

use crate::core::config::AcpConfig;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::process::Command;

/// Metadata describing a single J-Code model provider and its canonical aliases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JcodeProviderInfo {
    /// Canonical lowercase provider identifier (e.g. `"antigravity"`, `"moonshotai"`, `"openai"`).
    pub id: String,
    /// Human-readable provider name returned by `jcode` or builtin metadata.
    pub display_name: String,
    /// Authentication mechanism label (e.g. `"OAuth"`, `"API key"`, `"device code"`, `"CLI"`).
    #[serde(default)]
    pub auth_kind: String,
    /// Alternative IDs, display strings, and shorthand aliases resolved to `id`.
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Multi-index lookup table built from seeded and live `jcode` provider metadata.
#[derive(Debug, Clone)]
pub struct ProviderRegistry {
    /// Merged list of unique providers (order reflects `HashMap` collection, not display rank).
    pub providers: Vec<JcodeProviderInfo>,
    /// Exact lowercase provider ID index (`"moonshotai"` -> info).
    pub by_id: HashMap<String, JcodeProviderInfo>,
    /// Case-folded display name and raw lowercase alias index (`"moonshot ai"` -> info).
    pub by_display_name_lower: HashMap<String, JcodeProviderInfo>,
    /// Punctuation-stripped alphanumeric index (`"moonshotai"`, `"zai"` -> info) for fuzzy matching.
    pub by_normalized_key: HashMap<String, JcodeProviderInfo>,
}

/// Default provider presentation order applied after user-configured `AcpConfig::provider_order`
/// and before alphabetical fallback for any remaining providers.
pub const DEFAULT_PROVIDER_ORDER: &[&str] = &[
    "antigravity",
    "openai",
    "copilot",
    "opencode-go",
    "claude",
    "gemini",
    "openrouter",
    "zai",
    "kimi",
    "deepseek",
    "xai",
    "opencode",
    "jcode",
];

/// Returns the compact badge/tag short label for known provider IDs (e.g. `"AG"`, `"OR"`, `"HF"`),
/// used in model picker labels and compact route suffixes. Returns `None` for unknown IDs.
pub fn provider_short_label_builtin(id: &str) -> Option<&'static str> {
    match id {
        "antigravity" => Some("AG"),
        "openai" => Some("OAI"),
        "openai-api" => Some("OAI API"),
        "copilot" => Some("Copilot"),
        "opencode-go" => Some("OC Go"),
        "opencode" => Some("OC Zen"),
        "claude" => Some("Claude"),
        "anthropic-api" => Some("Anthropic"),
        "gemini" => Some("Gemini"),
        "gemini-api" => Some("Gemini API"),
        "openrouter" => Some("OR"),
        "zai" => Some("Z.AI"),
        "kimi" => Some("Kimi"),
        "deepseek" => Some("DeepSeek"),
        "xai" => Some("xAI"),
        "grok-build" => Some("Grok"),
        "mistral" => Some("Mistral"),
        "groq" => Some("Groq"),
        "minimax" => Some("MiniMax"),
        "xiaomi-mimo" => Some("MiMo"),
        "meta-muse" | "muse-subscription" => Some("Muse"),
        "alibaba-coding-plan" => Some("Alibaba"),
        "ollama" => Some("Ollama"),
        "lmstudio" => Some("LM Studio"),
        "jcode" => Some("J-Code"),
        "openai-compatible" => Some("Custom"),
        "azure" => Some("Azure"),
        "bedrock" => Some("Bedrock"),
        "cursor" => Some("Cursor"),
        "fireworks" => Some("Fireworks"),
        "togetherai" => Some("Together"),
        "deepinfra" => Some("DeepInfra"),
        "perplexity" => Some("Perplexity"),
        "cerebras" => Some("Cerebras"),
        "chutes" => Some("Chutes"),
        "huggingface" => Some("HF"),
        "moonshotai" => Some("Moonshot"),
        "nvidia-nim" => Some("NIM"),
        "novita" => Some("Novita"),
        "nebius" => Some("Nebius"),
        "venice" => Some("Venice"),
        "conifer" => Some("Conifer"),
        "baseten" => Some("Baseten"),
        "scaleway" => Some("Scaleway"),
        "302ai" => Some("302.AI"),
        "cortecs" => Some("Cortecs"),
        "comtegra" => Some("Comtegra"),
        "fpt" => Some("FPT"),
        "firmware" => Some("Firmware"),
        "stackit" => Some("STACKIT"),
        "belvedir" => Some("Belvedir"),
        "orcarouter" => Some("OrcaRouter"),
        "celeris" => Some("Celeris"),
        "yolo-auto" => Some("Yolo-Auto"),
        _ => None,
    }
}

/// Returns the polished human-readable menu label for known provider IDs (e.g. `"GitHub Copilot"`,
/// `"OpenCode Go"`, `"Anthropic"`), overriding raw CLI labels where cleaner wording is preferred.
pub fn provider_menu_label_builtin(id: &str) -> Option<&'static str> {
    match id {
        "antigravity" => Some("Antigravity"),
        "openai" => Some("OpenAI"),
        "openai-api" => Some("OpenAI API"),
        "copilot" => Some("GitHub Copilot"),
        "opencode-go" => Some("OpenCode Go"),
        "opencode" => Some("OpenCode Zen"),
        "claude" => Some("Anthropic"),
        "anthropic-api" => Some("Anthropic API"),
        "gemini" => Some("Gemini"),
        "gemini-api" => Some("Gemini API"),
        "openrouter" => Some("OpenRouter"),
        "zai" => Some("Z.AI"),
        "kimi" => Some("Kimi Code"),
        "deepseek" => Some("DeepSeek"),
        "xai" => Some("xAI"),
        "grok-build" => Some("Grok Build"),
        "mistral" => Some("Mistral"),
        "groq" => Some("Groq"),
        "minimax" => Some("MiniMax"),
        "xiaomi-mimo" => Some("Xiaomi MiMo"),
        "meta-muse" => Some("Meta Muse"),
        "muse-subscription" => Some("Muse"),
        "alibaba-coding-plan" => Some("Alibaba Coding Plan"),
        "ollama" => Some("Ollama"),
        "lmstudio" => Some("LM Studio"),
        "jcode" => Some("J-Code"),
        "openai-compatible" => Some("OpenAI-Compatible"),
        "azure" => Some("Azure OpenAI"),
        "bedrock" => Some("Amazon Bedrock"),
        "cursor" => Some("Cursor"),
        "fireworks" => Some("Fireworks AI"),
        "togetherai" => Some("Together AI"),
        "deepinfra" => Some("Deep Infra"),
        "perplexity" => Some("Perplexity"),
        "cerebras" => Some("Cerebras"),
        "chutes" => Some("Chutes"),
        "huggingface" => Some("Hugging Face"),
        "moonshotai" => Some("Moonshot AI"),
        "nvidia-nim" => Some("NVIDIA NIM"),
        "novita" => Some("Novita AI"),
        "nebius" => Some("Nebius"),
        "venice" => Some("Venice AI"),
        "conifer" => Some("Conifer"),
        "baseten" => Some("Baseten"),
        "scaleway" => Some("Scaleway"),
        "302ai" => Some("302.AI"),
        "cortecs" => Some("Cortecs"),
        "comtegra" => Some("Comtegra GPU Cloud"),
        "fpt" => Some("FPT AI Marketplace"),
        "firmware" => Some("Firmware"),
        "stackit" => Some("STACKIT"),
        "belvedir" => Some("Belvedir"),
        "orcarouter" => Some("OrcaRouter"),
        "celeris" => Some("Celeris"),
        "yolo-auto" => Some("Yolo-Auto"),
        _ => None,
    }
}

// Ref: refs/jcode/master/crates/jcode-provider-metadata/src/catalog.rs (LOGIN_PROVIDERS, OPENAI_COMPAT_PROFILES)
// Ref: refs/jcode/master/crates/jcode-provider-metadata/src/muse.rs (Meta Muse entries)
// Ref: refs/jcode/master/src/cli/commands/report_info.rs (list_cli_providers)
/// Returns the built-in baseline catalog of J-Code providers, display names, auth kinds, and aliases.
///
/// Used as the static seed so alias resolution (`"moonshot"` -> `"moonshotai"`, `"or"` -> `"openrouter"`,
/// `"ag"` -> `"antigravity"`) and menu formatting work even when `jcode provider list` is unavailable
/// or offline, while `build_provider_registry` layers live CLI updates on top.
fn seed_providers() -> Vec<JcodeProviderInfo> {
    let entries: &[(&str, &str, &str, &[&str])] = &[
        (
            "antigravity",
            "Antigravity",
            "OAuth",
            &["google (antigravity)", "ag"],
        ),
        (
            "claude",
            "Anthropic",
            "OAuth",
            &["anthropic/claude", "anthropic"],
        ),
        ("openai", "OpenAI", "OAuth", &["chatgpt", "gpt"]),
        (
            "openai-api",
            "OpenAI API",
            "API key",
            &[
                "openai-key",
                "openai-apikey",
                "openai-platform",
                "platform-openai",
            ],
        ),
        (
            "anthropic-api",
            "Anthropic API",
            "API key",
            &["claude-api", "anthropic-key", "claude-key"],
        ),
        (
            "copilot",
            "Copilot",
            "device code",
            &["github copilot", "github"],
        ),
        (
            "opencode-go",
            "OpenCode Go",
            "API key",
            &["opencodego", "oc-go"],
        ),
        (
            "opencode",
            "OpenCode Zen",
            "API key",
            &["opencode-zen", "zen"],
        ),
        (
            "gemini",
            "Gemini",
            "OAuth",
            &[
                "gemini code assist (cloud)",
                "google gemini",
                "gemini-code-assist",
            ],
        ),
        (
            "gemini-api",
            "Gemini API",
            "API key",
            &[
                "gemini-key",
                "gemini-apikey",
                "google-ai-studio",
                "ai-studio",
            ],
        ),
        ("openrouter", "OpenRouter", "API key", &["or"]),
        (
            "zai",
            "Z.AI",
            "API key",
            &["z.ai", "z-ai", "zai-coding", "zhipu"],
        ),
        (
            "kimi",
            "Kimi Code",
            "API key",
            &["kimi-code", "kimi-coding"],
        ),
        ("deepseek", "DeepSeek", "API key", &[]),
        ("xai", "xAI", "API key", &["x.ai", "x-ai", "grok"]),
        ("grok-build", "Grok Build", "CLI", &[]),
        ("mistral", "Mistral", "API key", &["mistralai"]),
        ("groq", "Groq", "API key", &[]),
        ("minimax", "MiniMax", "API key", &["minimaxi", "minimax-ai"]),
        (
            "xiaomi-mimo",
            "Xiaomi MiMo",
            "API key",
            &["mimo", "xiaomi", "xiaomi-mimo-api"],
        ),
        (
            "meta-muse",
            "Meta Model API",
            "API key",
            &["muse", "meta", "muse-spark", "meta-model-api", "meta-ai"],
        ),
        (
            "muse-subscription",
            "Muse subscription (experimental)",
            "device code",
            &["muse-sub"],
        ),
        (
            "alibaba-coding-plan",
            "Alibaba Cloud Coding Plan",
            "API key",
            &["alibaba", "bailian"],
        ),
        ("ollama", "Ollama", "local endpoint", &[]),
        ("lmstudio", "LM Studio", "local endpoint", &["lm-studio"]),
        (
            "jcode",
            "Jcode Subscription",
            "API key",
            &["subscription", "jcode-subscription"],
        ),
        (
            "openai-compatible",
            "OpenAI-compatible",
            "API key",
            &["openai_compatible", "custom", "compat"],
        ),
        (
            "azure",
            "Azure OpenAI",
            "API key / CLI",
            &["aoai", "azure-openai"],
        ),
        (
            "bedrock",
            "AWS Bedrock",
            "AWS",
            &["aws-bedrock", "aws bedrock", "amazon bedrock"],
        ),
        ("cursor", "Cursor", "CLI", &[]),
        (
            "fireworks",
            "Fireworks",
            "API key",
            &["fireworks-ai", "fireworks.ai"],
        ),
        (
            "togetherai",
            "Together AI",
            "API key",
            &["together", "together-ai"],
        ),
        ("deepinfra", "Deep Infra", "API key", &["deep-infra"]),
        ("perplexity", "Perplexity", "API key", &["pplx"]),
        ("cerebras", "Cerebras", "API key", &[]),
        ("chutes", "Chutes", "API key", &[]),
        (
            "huggingface",
            "Hugging Face",
            "API key",
            &["hugging-face", "hf"],
        ),
        (
            "moonshotai",
            "Moonshot AI",
            "API key",
            &["moonshot-ai", "moonshot"],
        ),
        ("nvidia-nim", "NVIDIA NIM", "API key", &["nim", "nvidia"]),
        (
            "novita",
            "Novita AI",
            "API key",
            &["novita-ai", "novita.ai"],
        ),
        (
            "nebius",
            "Nebius Token Factory",
            "API key",
            &["nebius token factory"],
        ),
        (
            "venice",
            "Venice AI",
            "API key",
            &["venice-ai", "veniceai", "venice.ai"],
        ),
        ("conifer", "Conifer", "API key", &["conifer-api"]),
        ("302ai", "302.AI", "API key", &["302.ai", "302-ai"]),
        ("baseten", "Baseten", "API key", &[]),
        ("scaleway", "Scaleway", "API key", &[]),
        ("cortecs", "Cortecs", "API key", &[]),
        (
            "comtegra",
            "Comtegra GPU Cloud",
            "API key",
            &["comtegra-gpu-cloud"],
        ),
        ("fpt", "FPT AI Marketplace", "API key", &["fpt-ai"]),
        ("firmware", "Firmware", "API key", &[]),
        ("stackit", "STACKIT", "API key", &[]),
        ("belvedir", "Belvedir", "API key", &[]),
        ("orcarouter", "OrcaRouter", "API key", &["orca-router"]),
        (
            "celeris",
            "Celeris",
            "API key",
            &["celeris-ai", "celeris1", "celeris-1"],
        ),
        ("yolo-auto", "Yolo-Auto", "API key", &[]),
    ];
    entries
        .iter()
        .map(|(id, display, auth, aliases)| JcodeProviderInfo {
            id: (*id).to_string(),
            display_name: (*display).to_string(),
            auth_kind: (*auth).to_string(),
            aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
        })
        .collect()
}

/// Strips non-alphanumeric characters and ASCII-lowercases `text` for punctuation-insensitive
/// provider alias matching (for example `"Z.AI"` and `"z-ai"` both normalize to `"zai"`).
fn normalize_provider_key(text: &str) -> String {
    text.to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// Top-level JSON envelope emitted by `jcode provider list --json --no-update`.
#[derive(Deserialize)]
struct LiveProviderListPayload {
    /// Array of discovered provider entries (`None` when omitted by older CLI versions).
    providers: Option<Vec<LiveProviderEntry>>,
}

/// Single entry inside `jcode provider list --json --no-update` output.
#[derive(Deserialize)]
struct LiveProviderEntry {
    /// Canonical provider ID reported by `jcode`.
    id: Option<String>,
    /// Display name reported by `jcode`.
    display_name: Option<String>,
    /// Auth mechanism string reported by `jcode`.
    auth_kind: Option<String>,
    /// Raw JSON alias values (non-string values are ignored defensively).
    aliases: Option<Vec<serde_json::Value>>,
}

/// Executes `jcode provider list --json --no-update` with `env_pairs` and parses valid provider rows.
///
/// Drops empty IDs and the meta-entry `"auto"` (which represents J-Code's auto-routing mode rather
/// than a concrete provider). Returns an empty `Vec` if `jcode` fails or returns malformed JSON.
pub fn load_jcode_providers(
    jcode_bin: &str,
    env_pairs: &[(String, String)],
) -> Vec<JcodeProviderInfo> {
    let mut cmd = Command::new(jcode_bin);
    cmd.args(["provider", "list", "--json", "--no-update"]);
    for (k, v) in env_pairs {
        cmd.env(k, v);
    }
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_slice::<LiveProviderListPayload>(&out.stdout) else {
        return Vec::new();
    };
    let Some(providers) = parsed.providers else {
        return Vec::new();
    };

    let mut list = Vec::new();
    for p in providers {
        let Some(raw_id) = p.id else { continue };
        let id = raw_id.trim().to_ascii_lowercase();
        if id.is_empty() || id == "auto" {
            continue;
        }
        let display_name = p
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_string();
        let auth_kind = p
            .auth_kind
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let aliases = p
            .aliases
            .unwrap_or_default()
            .into_iter()
            .filter_map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .collect();
        list.push(JcodeProviderInfo {
            id,
            display_name,
            auth_kind,
            aliases,
        });
    }
    list
}

/// Builds a `ProviderRegistry` by seeding built-in providers and merging `live_providers` on top.
///
/// For matching provider IDs, seeded and live aliases are unioned (deduplicated while preserving
/// seeded display name as an alias), and live `display_name` / `auth_kind` replace empty or stale
/// seed values. Populates `by_id`, `by_display_name_lower`, and `by_normalized_key` lookup maps;
/// seed aliases win key collisions via `or_insert_with` so newly added aliases do not hijack existing IDs.
pub fn build_provider_registry(live_providers: &[JcodeProviderInfo]) -> ProviderRegistry {
    let mut merged: HashMap<String, JcodeProviderInfo> = HashMap::new();
    for seed in seed_providers() {
        merged.insert(seed.id.clone(), seed);
    }

    // Merge live CLI providers into the static seed map, preserving seeded aliases and
    // adding the previous display name as an alias when a live entry renames it.
    for live in live_providers {
        let id = live.id.trim().to_ascii_lowercase();
        if id.is_empty() || id == "auto" {
            continue;
        }
        let prev = merged.get(&id).cloned();
        let mut alias_set = Vec::new();
        let mut seen = HashSet::new();
        let mut push_alias = |s: String| {
            if seen.insert(s.clone()) {
                alias_set.push(s);
            }
        };
        if let Some(ref p) = prev {
            for a in &p.aliases {
                push_alias(a.clone());
            }
        }
        for a in &live.aliases {
            push_alias(a.to_ascii_lowercase());
        }
        if let Some(ref p) = prev
            && !p.display_name.is_empty()
        {
            push_alias(p.display_name.to_ascii_lowercase());
        }
        let display_name = if !live.display_name.is_empty() {
            live.display_name.clone()
        } else {
            prev.as_ref()
                .map(|p| p.display_name.clone())
                .unwrap_or_else(|| id.clone())
        };
        let auth_kind = if !live.auth_kind.is_empty() {
            live.auth_kind.clone()
        } else {
            prev.map(|p| p.auth_kind).unwrap_or_default()
        };
        merged.insert(
            id.clone(),
            JcodeProviderInfo {
                id,
                display_name,
                auth_kind,
                aliases: alias_set,
            },
        );
    }

    let mut by_id = HashMap::new();
    let mut by_display_name_lower = HashMap::new();
    let mut by_normalized_key = HashMap::new();
    let providers: Vec<JcodeProviderInfo> = merged.into_values().collect();

    for info in &providers {
        by_id.insert(info.id.clone(), info.clone());
        by_display_name_lower.insert(info.display_name.to_ascii_lowercase(), info.clone());
        let norm_id = normalize_provider_key(&info.id);
        if !norm_id.is_empty() {
            by_normalized_key.insert(norm_id, info.clone());
        }
        let norm_disp = normalize_provider_key(&info.display_name);
        if !norm_disp.is_empty() {
            by_normalized_key.insert(norm_disp, info.clone());
        }
        for alias in &info.aliases {
            let lower = alias.to_ascii_lowercase();
            by_display_name_lower
                .entry(lower)
                .or_insert_with(|| info.clone());
            let norm = normalize_provider_key(alias);
            if !norm.is_empty() {
                by_normalized_key
                    .entry(norm)
                    .or_insert_with(|| info.clone());
            }
        }
    }

    ProviderRegistry {
        providers,
        by_id,
        by_display_name_lower,
        by_normalized_key,
    }
}

/// Canonicalizes raw provider names or aliases to a lowercase provider ID (`"moonshot"` -> `"moonshotai"`).
///
/// Lookup precedence: exact `by_id`, exact lowercase `by_display_name_lower` (including aliases),
/// punctuation-stripped `by_normalized_key`, and finally a hyphenated ASCII slug fallback for
/// unrecognized custom providers. Empty/whitespace input returns `""`.
pub fn resolve_provider_id(provider_name: &str, registry: &ProviderRegistry) -> String {
    let trimmed = provider_name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(info) = registry.by_id.get(&lower) {
        return info.id.clone();
    }
    if let Some(info) = registry.by_display_name_lower.get(&lower) {
        return info.id.clone();
    }
    let norm = normalize_provider_key(trimmed);
    if !norm.is_empty()
        && let Some(info) = registry.by_normalized_key.get(&norm)
    {
        return info.id.clone();
    }

    // Fallback: collapse runs of non-alphanumeric characters into single '-' hyphens for unknown providers.
    let mut slug = String::with_capacity(lower.len());
    let mut last_dash = true;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Returns the compact display label for `provider_id` (`provider_short_label_builtin`), falling back
/// to `fallback_display_name` (if non-empty) or the raw `provider_id`.
pub fn get_provider_short_label(provider_id: &str, fallback_display_name: Option<&str>) -> String {
    let id = provider_id.trim().to_ascii_lowercase();
    if let Some(label) = provider_short_label_builtin(&id) {
        return label.to_string();
    }
    if let Some(fb) = fallback_display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return fb.to_string();
    }
    provider_id.to_string()
}

/// Returns the menu display label for `provider_id`, checking `provider_menu_label_builtin`,
/// `registry.by_id` display name, `fallback_display_name`, and finally raw `provider_id`.
pub fn get_provider_menu_label(
    provider_id: &str,
    registry: Option<&ProviderRegistry>,
    fallback_display_name: Option<&str>,
) -> String {
    let id = provider_id.trim().to_ascii_lowercase();
    if let Some(label) = provider_menu_label_builtin(&id) {
        return label.to_string();
    }
    if let Some(reg) = registry
        && let Some(info) = reg.by_id.get(&id)
    {
        let trimmed = info.display_name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(fb) = fallback_display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return fb.to_string();
    }
    provider_id.to_string()
}

/// Applies `enabled_providers` (allowlist) then `disabled_providers`, and sorts by user order -> `DEFAULT_PROVIDER_ORDER` -> alpha.
///
/// Input IDs are trimmed, lowercased, and deduplicated before filtering. If `enabled_providers`
/// is empty, all non-disabled providers remain eligible. User-specified `provider_order` entries
/// receive lower rank indices ahead of `DEFAULT_PROVIDER_ORDER`, with `or_insert` ensuring custom
/// positions take precedence when an ID appears in both lists.
pub fn filter_and_order_providers(provider_ids: &[String], config: &AcpConfig) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for raw in provider_ids {
        let id = raw.trim().to_ascii_lowercase();
        if !id.is_empty() && seen.insert(id.clone()) {
            unique.push(id);
        }
    }

    let enabled_set: HashSet<String> = config
        .enabled_providers
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let disabled_set: HashSet<String> = config
        .disabled_providers
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut filtered: Vec<String> = unique
        .into_iter()
        .filter(|id| {
            if !enabled_set.is_empty() && !enabled_set.contains(id) {
                return false;
            }
            if disabled_set.contains(id) {
                return false;
            }
            true
        })
        .collect();

    // User `provider_order` precedes `DEFAULT_PROVIDER_ORDER`; first occurrence wins via `or_insert`.
    let mut order_rank = HashMap::new();
    for (idx, id) in config
        .provider_order
        .iter()
        .map(|s| s.as_str())
        .chain(DEFAULT_PROVIDER_ORDER.iter().copied())
        .enumerate()
    {
        let key = id.to_ascii_lowercase();
        order_rank.entry(key).or_insert(idx);
    }

    filtered.sort_by(|a, b| {
        let ra = order_rank.get(a).copied().unwrap_or(usize::MAX);
        let rb = order_rank.get(b).copied().unwrap_or(usize::MAX);
        ra.cmp(&rb).then_with(|| a.cmp(b))
    });
    filtered
}

/// Resolves the target provider argument passed to `/usage <provider>`.
///
/// Handles empty input (defaults to `current_provider_id`), `"all"` / `"--all"` -> `"all"`,
/// and the `"oc"` shorthand -> `"opencode-go"`, delegating other values to `resolve_provider_id`
/// with fallback to `current_provider_id` if resolution yields an empty string.
pub fn resolve_usage_target_provider(
    arg: &str,
    current_provider_id: &str,
    registry: &ProviderRegistry,
) -> String {
    let trimmed = arg.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return current_provider_id.to_string();
    }
    if trimmed == "all" || trimmed == "--all" {
        return "all".to_string();
    }
    if trimmed == "oc" {
        return "opencode-go".to_string();
    }
    let resolved = resolve_provider_id(&trimmed, registry);
    if resolved.is_empty() {
        current_provider_id.to_string()
    } else {
        resolved
    }
}

/// Returns `true` when a `jcode usage` section heading belongs to `target_provider_id`.
///
/// Matches against the raw target ID, hyphen-to-space variant, and registered display name /
/// aliases (requiring length `>= 3` for substring checks so short aliases like `"ag"` or `"or"`
/// do not falsely match unrelated words), falling back to normalized alphanumeric containment.
pub fn matches_usage_heading(
    heading_title: &str,
    target_provider_id: &str,
    registry: &ProviderRegistry,
) -> bool {
    let title_lower = heading_title.trim().to_ascii_lowercase();
    let target_lower = target_provider_id.trim().to_ascii_lowercase();
    if title_lower.is_empty() || target_lower.is_empty() {
        return false;
    }
    if title_lower == target_lower {
        return true;
    }

    let mut candidates = Vec::new();
    candidates.push(target_lower.clone());
    candidates.push(target_lower.replace('-', " "));
    if let Some(info) = registry.by_id.get(&target_lower) {
        candidates.push(info.display_name.to_ascii_lowercase());
        for alias in &info.aliases {
            candidates.push(alias.to_ascii_lowercase());
        }
    }

    for cand in candidates {
        if cand.is_empty() {
            continue;
        }
        if title_lower == cand {
            return true;
        }
        // Guard substring matching to >= 3 chars so 2-letter aliases ("ag", "or", "hf")
        // cannot match substrings inside unrelated provider headings.
        if cand.len() >= 3 && title_lower.contains(&cand) {
            return true;
        }
    }

    let title_norm = normalize_provider_key(&title_lower);
    let target_norm = normalize_provider_key(&target_lower);
    !title_norm.is_empty()
        && !target_norm.is_empty()
        && (title_norm == target_norm || title_norm.contains(&target_norm))
}
