use crate::core::config::AcpConfig;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JcodeProviderInfo {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub auth_kind: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderRegistry {
    pub providers: Vec<JcodeProviderInfo>,
    pub by_id: HashMap<String, JcodeProviderInfo>,
    pub by_display_name_lower: HashMap<String, JcodeProviderInfo>,
    pub by_normalized_key: HashMap<String, JcodeProviderInfo>,
}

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
        _ => None,
    }
}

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
        "venice" => Some("Venice"),
        "conifer" => Some("Conifer"),
        _ => None,
    }
}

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
        ("openai-api", "OpenAI API", "API key", &[]),
        ("anthropic-api", "Anthropic API", "API key", &[]),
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
            &["gemini code assist (cloud)", "google gemini"],
        ),
        ("gemini-api", "Gemini API", "API key", &[]),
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
            &["kimi-code", "kimi-coding", "moonshot"],
        ),
        ("deepseek", "DeepSeek", "API key", &[]),
        ("xai", "xAI", "API key", &["x.ai", "x-ai", "grok"]),
        ("grok-build", "Grok Build", "CLI", &[]),
        ("mistral", "Mistral", "API key", &["mistralai"]),
        ("groq", "Groq", "API key", &[]),
        ("minimax", "MiniMax", "API key", &[]),
        ("xiaomi-mimo", "Xiaomi MiMo", "API key", &["mimo"]),
        ("meta-muse", "Meta Muse", "API key", &["muse"]),
        ("muse-subscription", "Muse Subscription", "device code", &[]),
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
            &["custom", "compat"],
        ),
        (
            "azure",
            "Azure OpenAI",
            "API key / CLI",
            &["aoai", "azure-openai"],
        ),
        ("bedrock", "Amazon Bedrock", "AWS", &["aws-bedrock"]),
        ("cursor", "Cursor", "CLI", &[]),
        ("fireworks", "Fireworks AI", "API key", &["fireworks-ai"]),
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
        ("moonshotai", "Moonshot AI", "API key", &["moonshot-ai"]),
        ("nvidia-nim", "NVIDIA NIM", "API key", &["nim"]),
        ("novita", "Novita AI", "API key", &["novita-ai"]),
        ("nebius", "Nebius", "API key", &[]),
        ("venice", "Venice", "API key", &[]),
        ("conifer", "Conifer", "API key", &["conifer-api"]),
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

fn normalize_provider_key(text: &str) -> String {
    text.to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

#[derive(Deserialize)]
struct LiveProviderListPayload {
    providers: Option<Vec<LiveProviderEntry>>,
}

#[derive(Deserialize)]
struct LiveProviderEntry {
    id: Option<String>,
    display_name: Option<String>,
    auth_kind: Option<String>,
    aliases: Option<Vec<serde_json::Value>>,
}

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

pub fn build_provider_registry(live_providers: &[JcodeProviderInfo]) -> ProviderRegistry {
    let mut merged: HashMap<String, JcodeProviderInfo> = HashMap::new();
    for seed in seed_providers() {
        merged.insert(seed.id.clone(), seed);
    }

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
