use crate::core::config::AcpConfig;
use crate::core::paths::{atomic_write_json_pretty, env_with_fallback, unix_millis_now};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

pub const DEFAULT_MODELS_DEV_URL: &str = "https://models.dev/models.json";
pub const MODELS_DEV_CACHE_TTL_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsDevNameCache {
    pub fetched_at: u64,
    pub names: HashMap<String, String>,
    #[serde(default)]
    pub token_casing: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct ModelNameResolver {
    pub t3_names: HashMap<String, String>,
    pub models_dev_names: HashMap<String, String>,
    pub jcode_names: HashMap<String, String>,
    pub token_casing: HashMap<String, String>,
}

pub fn seed_token_casing() -> HashMap<String, String> {
    let pairs = [
        ("glm", "GLM"),
        ("gpt", "GPT"),
        ("deepseek", "DeepSeek"),
        ("minimax", "MiniMax"),
        ("mimo", "MiMo"),
        ("qwen", "Qwen"),
        ("longcat", "LongCat"),
        ("subq", "SubQ"),
        ("xai", "xAI"),
        ("openrouter", "OpenRouter"),
        ("ai", "AI"),
        ("api", "API"),
        ("cli", "CLI"),
        ("oss", "OSS"),
        ("vl", "VL"),
        ("moe", "MoE"),
        ("it", "IT"),
        ("sealion", "SEA-LION"),
    ];
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

const MODIFIER_SUFFIXES: &[&str] = &[
    "fast",
    "thinking",
    "preview",
    "free",
    "contributor",
    "latest",
    "beta",
    "alpha",
    "pro",
    "flash",
    "mini",
    "max",
    "plus",
    "lite",
    "nano",
    "turbo",
    "codex",
    "coder",
];

static VENDOR_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^:]{2,36}:\s+").expect("valid regex"));
static LATEST_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*\(latest\)\s*$").expect("valid regex"));
static MULTI_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s{2,}").expect("valid regex"));
static O_SERIES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^o\d+(?:\b|[-.])").expect("valid regex"));
static ALPHA_STEM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z]{2,14})\d+(?:\.\d+)*$").expect("valid regex"));
static TRAILING_PAREN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\(([^()]+)\)\s*$").expect("valid regex"));
static BRACKET_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").expect("valid regex"));
static STEM_VER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z]+)(\d+(?:\.\d+)*)$").expect("valid regex"));

pub fn get_models_dev_cache_path(jcode_dir: &Path) -> PathBuf {
    jcode_dir.join("models-dev-names-cache.json")
}

pub fn clean_registry_display_name(raw_name: &str) -> String {
    let mut name = raw_name.trim().replace('_', " ");
    if name.is_empty() {
        return String::new();
    }
    name = VENDOR_PREFIX_RE.replace(&name, "").into_owned();
    name = LATEST_TAG_RE.replace(&name, "").into_owned();
    name = MULTI_SPACE_RE.replace_all(&name, " ").trim().to_string();
    if name.is_empty() {
        return String::new();
    }

    if name == name.to_lowercase()
        && name.chars().any(|c| c.is_ascii_alphabetic())
        && !O_SERIES_RE.is_match(&name)
    {
        return String::new();
    }
    name
}

fn has_mixed_camel(token: &str) -> bool {
    let bytes = token.as_bytes();
    let has_upper = bytes.iter().any(|b| b.is_ascii_uppercase());
    if !has_upper {
        return false;
    }
    for w in bytes.windows(2) {
        if w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase() {
            return true;
        }
    }
    // Check pattern [A-Z].*[a-z].*[A-Z]
    if let Some(first_up) = bytes.iter().position(|b| b.is_ascii_uppercase())
        && let Some(rel_low) = bytes[first_up + 1..]
            .iter()
            .position(|b| b.is_ascii_lowercase())
    {
        let low_idx = first_up + 1 + rel_low;
        if bytes[low_idx + 1..].iter().any(|b| b.is_ascii_uppercase()) {
            return true;
        }
    }
    false
}

pub fn extract_token_casing_from_names<'a, I>(names: I) -> HashMap<String, String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut counts: HashMap<String, HashMap<String, usize>> = HashMap::new();
    let mut record = |canonical: &str| {
        let key = canonical.to_ascii_lowercase();
        let entry = counts.entry(key).or_default();
        *entry.entry(canonical.to_string()).or_insert(0) += 1;
    };

    for name in names {
        if name.is_empty() {
            continue;
        }
        for token in name.split(|c: char| {
            c.is_whitespace() || matches!(c, '-' | '/' | '(' | ')' | '[' | ']' | ',' | ':')
        }) {
            if token.is_empty() {
                continue;
            }
            if (2..=8).contains(&token.len()) && token.chars().all(|c| c.is_ascii_uppercase()) {
                record(token);
                continue;
            }
            if has_mixed_camel(token) {
                record(token);
                continue;
            }
            if let Some(caps) = ALPHA_STEM_RE.captures(token) {
                let stem = &caps[1];
                if stem.chars().any(|c| c.is_ascii_uppercase()) {
                    record(stem);
                }
            }
        }
    }

    let mut out = HashMap::new();
    for (key, variants) in counts {
        if let Some((best, _)) = variants.into_iter().max_by_key(|(_, count)| *count) {
            out.insert(key, best);
        }
    }
    out
}

fn index_slug_name(map: &mut HashMap<String, String>, raw_slug: &str, clean_name: &str) {
    let lower = raw_slug.trim().to_ascii_lowercase();
    if lower.is_empty() || clean_name.is_empty() {
        return;
    }
    map.insert(lower.clone(), clean_name.to_string());
    map.insert(lower.replace('.', "-"), clean_name.to_string());
    if let Some(slash_idx) = lower.rfind('/') {
        let bare = &lower[slash_idx + 1..];
        if !bare.is_empty() {
            map.entry(bare.to_string())
                .or_insert_with(|| clean_name.to_string());
            let bare_norm = bare.replace('.', "-");
            map.entry(bare_norm)
                .or_insert_with(|| clean_name.to_string());
        }
    }
}

#[derive(Deserialize)]
struct ModelEntryRaw {
    id: Option<String>,
    slug: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct ModelsContainer {
    models: Option<Vec<ModelEntryRaw>>,
}

#[derive(Deserialize)]
struct T3ManifestFile {
    manifest: Option<T3ManifestBody>,
}

#[derive(Deserialize)]
struct T3ManifestBody {
    providers: Option<HashMap<String, ModelsContainer>>,
}

fn index_models_slice(map: &mut HashMap<String, String>, list: &[ModelEntryRaw]) {
    for m in list {
        let slug = m.slug.as_deref().or(m.id.as_deref()).unwrap_or("");
        let clean = m
            .name
            .as_deref()
            .map(clean_registry_display_name)
            .unwrap_or_default();
        if !slug.is_empty() && !clean.is_empty() {
            index_slug_name(map, slug, &clean);
        }
    }
}

fn load_local_name_maps(
    jcode_dir: &Path,
    t3_dir: &Path,
    appdata_dir: Option<&Path>,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut t3_names = HashMap::new();
    let mut jcode_names = HashMap::new();

    // 1a. T3 provider caches (~/.t3/caches/*.json excluding jcode/auth/model-options)
    let t3_caches_dir = t3_dir.join("caches");
    if let Ok(entries) = fs::read_dir(&t3_caches_dir) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if !file.ends_with(".json")
                || file == "jcode.json"
                || file.starts_with("acp-auth-")
                || file.starts_with("acp-model-options-")
            {
                continue;
            }
            if let Ok(content) = fs::read_to_string(entry.path())
                && let Ok(parsed) = serde_json::from_str::<ModelsContainer>(&content)
                && let Some(models) = parsed.models
            {
                index_models_slice(&mut t3_names, &models);
            }
        }
    }

    // 1b. T3 model-manifest.json
    let manifest_path = t3_dir.join("userdata").join("model-manifest.json");
    if let Ok(content) = fs::read_to_string(manifest_path)
        && let Ok(parsed) = serde_json::from_str::<T3ManifestFile>(&content)
        && let Some(providers) = parsed.manifest.and_then(|m| m.providers)
    {
        for p in providers.into_values() {
            if let Some(models) = p.models {
                index_models_slice(&mut t3_names, &models);
            }
        }
    }

    // 1c. J-Code local provider model caches (~/.jcode/cache/*_models.json)
    let jcode_cache_dir = jcode_dir.join("cache");
    if let Ok(entries) = fs::read_dir(jcode_cache_dir) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if !file.ends_with("_models.json") {
                continue;
            }
            let Ok(content) = fs::read_to_string(entry.path()) else {
                continue;
            };
            if let Ok(arr) = serde_json::from_str::<Vec<ModelEntryRaw>>(&content) {
                for m in arr {
                    let slug = m.id.as_deref().or(m.slug.as_deref()).unwrap_or("");
                    let clean = m
                        .name
                        .as_deref()
                        .map(clean_registry_display_name)
                        .unwrap_or_default();
                    if !slug.is_empty() && !clean.is_empty() {
                        index_slug_name(&mut jcode_names, slug, &clean);
                    }
                }
            } else if let Ok(obj) = serde_json::from_str::<ModelsContainer>(&content)
                && let Some(models) = obj.models
            {
                for m in models {
                    let slug = m.id.as_deref().or(m.slug.as_deref()).unwrap_or("");
                    let clean = m
                        .name
                        .as_deref()
                        .map(clean_registry_display_name)
                        .unwrap_or_default();
                    if !slug.is_empty() && !clean.is_empty() {
                        index_slug_name(&mut jcode_names, slug, &clean);
                    }
                }
            }
        }
    }

    // Optional %APPDATA%/jcode/*_cache.json
    if let Some(appdata) = appdata_dir {
        let app_jcode_dir = appdata.join("jcode");
        if let Ok(entries) = fs::read_dir(app_jcode_dir) {
            for entry in entries.flatten() {
                let file = entry.file_name().to_string_lossy().into_owned();
                if !file.ends_with("_cache.json") {
                    continue;
                }
                let path = entry.path();
                if fs::metadata(&path)
                    .map(|m| m.len() > 1_000_000)
                    .unwrap_or(true)
                {
                    continue;
                }
                if let Ok(content) = fs::read_to_string(&path)
                    && let Ok(parsed) = serde_json::from_str::<ModelsContainer>(&content)
                    && let Some(models) = parsed.models
                {
                    for m in models {
                        let slug = m.id.as_deref().or(m.slug.as_deref()).unwrap_or("");
                        let clean = m
                            .name
                            .as_deref()
                            .map(clean_registry_display_name)
                            .unwrap_or_default();
                        if !slug.is_empty() && !clean.is_empty() {
                            index_slug_name(&mut jcode_names, slug, &clean);
                        }
                    }
                }
            }
        }
    }

    (t3_names, jcode_names)
}

pub fn parse_models_dev_payload(
    payload: &serde_json::Value,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut scored: HashMap<String, (String, u8)> = HashMap::new();
    let mut record_candidate = |key: String, clean_name: &str, score: u8| match scored.get(&key) {
        None => {
            scored.insert(key, (clean_name.to_string(), score));
        }
        Some((prev_name, prev_score))
            if score > *prev_score
                || (score == *prev_score && clean_name.len() < prev_name.len()) =>
        {
            scored.insert(key, (clean_name.to_string(), score));
        }
        _ => {}
    };

    if let Some(obj) = payload.as_object() {
        for (full_id, value) in obj {
            let Some(entry) = value.as_object() else {
                continue;
            };
            let raw_name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let clean_name = clean_registry_display_name(raw_name);
            if clean_name.is_empty() {
                continue;
            }
            let had_vendor_prefix = VENDOR_PREFIX_RE.is_match(raw_name.trim());
            let had_latest = LATEST_TAG_RE.is_match(raw_name);
            let score = if had_vendor_prefix { 0 } else { 2 } + if had_latest { 0 } else { 1 };

            let key_id = entry
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(full_id)
                .to_ascii_lowercase();
            let bare = key_id
                .rfind('/')
                .map(|idx| &key_id[idx + 1..])
                .unwrap_or(&key_id);
            if !bare.is_empty() {
                record_candidate(bare.to_string(), &clean_name, score);
                record_candidate(bare.replace('.', "-"), &clean_name, score);
            }
            if key_id.contains('/') {
                record_candidate(key_id, &clean_name, score);
            }
        }
    }

    let names: HashMap<String, String> = scored.into_iter().map(|(k, (v, _))| (k, v)).collect();
    let token_casing = extract_token_casing_from_names(names.values().map(String::as_str));
    (names, token_casing)
}

pub fn load_models_dev_cache(jcode_dir: &Path) -> Option<ModelsDevNameCache> {
    let cache_path = get_models_dev_cache_path(jcode_dir);
    let content = fs::read_to_string(cache_path).ok()?;
    let cache: ModelsDevNameCache = serde_json::from_str(&content).ok()?;
    Some(cache)
}

pub async fn refresh_models_dev_cache(
    jcode_dir: &Path,
    url_override: Option<&str>,
    timeout_ms: u64,
) -> Option<ModelsDevNameCache> {
    let url = url_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| env_with_fallback("T3CODE_JCODE_MODELS_DEV_URL", "JCODE_MODELS_DEV_URL"))
        .unwrap_or_else(|| DEFAULT_MODELS_DEV_URL.to_string());

    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .ok()?;
    let res = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let payload: serde_json::Value = res.json().await.ok()?;
    let (names, token_casing) = parse_models_dev_payload(&payload);
    if names.is_empty() {
        return None;
    }
    let cache = ModelsDevNameCache {
        fetched_at: unix_millis_now(),
        names,
        token_casing,
    };
    let cache_path = get_models_dev_cache_path(jcode_dir);
    let _ = atomic_write_json_pretty(&cache_path, &cache);
    Some(cache)
}

static IN_FLIGHT_REFRESHES: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub fn maybe_background_refresh_models_dev(config: &AcpConfig, jcode_dir: &Path) {
    if !config.models_dev_sync {
        return;
    }
    if let Some(existing) = load_models_dev_cache(jcode_dir) {
        let now = unix_millis_now();
        if now.saturating_sub(existing.fetched_at) < MODELS_DEV_CACHE_TTL_MS
            && !existing.names.is_empty()
        {
            return;
        }
    }
    let dir_buf = jcode_dir.to_path_buf();
    {
        let mut guard = IN_FLIGHT_REFRESHES
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !guard.insert(dir_buf.clone()) {
            return;
        }
    }
    tokio::spawn(async move {
        let _ = refresh_models_dev_cache(&dir_buf, None, 15_000).await;
        let mut guard = IN_FLIGHT_REFRESHES
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(&dir_buf);
    });
}

pub fn create_model_name_resolver(
    jcode_dir: &Path,
    t3_dir: &Path,
    appdata_dir: Option<&Path>,
) -> ModelNameResolver {
    let (t3_names, jcode_names) = load_local_name_maps(jcode_dir, t3_dir, appdata_dir);
    let models_dev_cache = load_models_dev_cache(jcode_dir);
    let models_dev_names = models_dev_cache
        .as_ref()
        .map(|c| c.names.clone())
        .unwrap_or_default();

    let mut token_casing = seed_token_casing();
    if let Some(cache) = models_dev_cache {
        for (k, v) in cache.token_casing {
            if !k.is_empty() && !v.is_empty() {
                token_casing.insert(k.to_ascii_lowercase(), v);
            }
        }
    }
    let local_casing = extract_token_casing_from_names(
        jcode_names
            .values()
            .chain(t3_names.values())
            .map(String::as_str),
    );
    for (k, v) in local_casing {
        if !k.is_empty() && !v.is_empty() {
            token_casing.insert(k.to_ascii_lowercase(), v);
        }
    }

    ModelNameResolver {
        t3_names,
        models_dev_names,
        jcode_names,
        token_casing,
    }
}

fn lookup_across_layers(slug: &str, resolver: &ModelNameResolver) -> Option<String> {
    let lower = slug.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let bare = lower.rfind('/').map(|i| &lower[i + 1..]).unwrap_or(&lower);
    let candidates = [
        lower.clone(),
        lower.replace('.', "-"),
        bare.to_string(),
        bare.replace('.', "-"),
    ];
    for map in [
        &resolver.t3_names,
        &resolver.models_dev_names,
        &resolver.jcode_names,
    ] {
        for key in &candidates {
            if let Some(hit) = map.get(key) {
                return Some(hit.clone());
            }
        }
    }
    None
}

fn is_numeric_version_token(word: &str) -> bool {
    !word.is_empty()
        && word
            .split('.')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
}

fn capitalize_first_ascii(lower: &str) -> String {
    let mut chars = lower.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
    }
}

fn format_fallback_token(word: &str, token_casing: &HashMap<String, String>) -> String {
    if word.is_empty() {
        return String::new();
    }
    if is_numeric_version_token(word) {
        return word.to_string();
    }
    let lower = word.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('v')
        && is_numeric_version_token(rest)
    {
        return format!("V{rest}");
    }
    if let Some(last) = lower.chars().last()
        && matches!(last, 'b' | 'm' | 'k')
    {
        let head = &lower[..lower.len() - 1];
        if is_numeric_version_token(head) {
            return format!("{head}{}", last.to_ascii_uppercase());
        }
    }
    // /^\d+[a-z]{1,2}$/
    let digit_len = lower.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_len > 0 {
        let tail = &lower[digit_len..];
        if (1..=2).contains(&tail.len()) && tail.chars().all(|c| c.is_ascii_alphabetic()) {
            return lower;
        }
    }

    if let Some(cased) = token_casing.get(&lower) {
        return cased.clone();
    }

    if let Some(caps) = STEM_VER_RE.captures(word) {
        let stem = &caps[1];
        let ver = &caps[2];
        let stem_lower = stem.to_ascii_lowercase();
        let stem_cased = token_casing.get(&stem_lower).cloned().unwrap_or_else(|| {
            if stem.len() == 1 {
                stem.to_ascii_uppercase()
            } else {
                capitalize_first_ascii(&stem_lower)
            }
        });
        return format!("{stem_cased}{ver}");
    }

    if word.len() > 1
        && word == word.to_ascii_uppercase()
        && word.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return word.to_string();
    }

    capitalize_first_ascii(&lower)
}

fn is_short_digits(s: &str) -> bool {
    (1..=2).contains(&s.len()) && s.chars().all(|c| c.is_ascii_digit())
}

fn format_with_dynamic_token_casing(slug: &str, token_casing: &HashMap<String, String>) -> String {
    let bare = slug.rfind('/').map(|i| &slug[i + 1..]).unwrap_or(slug);
    let mut merged: Vec<String> = Vec::new();
    for token in bare.split(|c: char| c == '-' || c == '_' || c.is_whitespace()) {
        if token.is_empty() {
            continue;
        }
        if let Some(prev) = merged.last_mut()
            && is_short_digits(prev)
            && is_short_digits(token)
        {
            prev.push('.');
            prev.push_str(token);
        } else {
            merged.push(token.to_string());
        }
    }
    merged
        .into_iter()
        .map(|w| format_fallback_token(&w, token_casing))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn format_model_display_name(raw_name: &str, resolver: Option<&ModelNameResolver>) -> String {
    let input = raw_name.trim();
    if input.is_empty() {
        return String::new();
    }

    let mut tags = Vec::new();
    let base_without_tags = BRACKET_TAG_RE
        .replace_all(input, |caps: &regex::Captures<'_>| {
            let trimmed = caps[1].trim();
            if !trimmed.is_empty() {
                tags.push(format!("[{trimmed}]"));
            }
            ""
        })
        .trim()
        .to_string();

    if base_without_tags.is_empty() {
        return tags.join(" ");
    }

    let default_resolver;
    let active_resolver = match resolver {
        Some(r) => r,
        None => {
            default_resolver = ModelNameResolver {
                t3_names: HashMap::new(),
                models_dev_names: HashMap::new(),
                jcode_names: HashMap::new(),
                token_casing: seed_token_casing(),
            };
            &default_resolver
        }
    };

    let mut formatted_core = lookup_across_layers(&base_without_tags, active_resolver);

    if formatted_core.is_none()
        && let Some(colon_idx) = base_without_tags.rfind(':')
        && colon_idx > 0
        && !base_without_tags.contains(' ')
    {
        let head = &base_without_tags[..colon_idx];
        let tail = &base_without_tags[colon_idx + 1..];
        if !head.is_empty() && !tail.is_empty() {
            let head_name = lookup_across_layers(head, active_resolver).unwrap_or_else(|| {
                format_with_dynamic_token_casing(head, &active_resolver.token_casing)
            });
            let tail_name = format_fallback_token(tail, &active_resolver.token_casing);
            formatted_core = Some(format!("{head_name}:{tail_name}"));
        }
    }

    if formatted_core.is_none() {
        let lower = base_without_tags.to_ascii_lowercase();
        for suffix in MODIFIER_SUFFIXES {
            let dash_suffix = format!("-{suffix}");
            if lower.ends_with(&dash_suffix) && base_without_tags.len() > dash_suffix.len() + 1 {
                let stem = &base_without_tags[..base_without_tags.len() - dash_suffix.len()];
                if let Some(stem_hit) = lookup_across_layers(stem, active_resolver) {
                    let mod_tok = format_fallback_token(suffix, &active_resolver.token_casing);
                    formatted_core = Some(format!("{stem_hit} {mod_tok}"));
                    break;
                }
            }
        }
    }

    let core = formatted_core.unwrap_or_else(|| {
        format_with_dynamic_token_casing(&base_without_tags, &active_resolver.token_casing)
    });

    if tags.is_empty() {
        core
    } else {
        format!("{core} {}", tags.join(" "))
    }
}

pub fn format_model_with_provider_label(display_name: &str, provider_short_label: &str) -> String {
    let clean = TRAILING_PAREN_RE.replace(display_name, " $1");
    let clean = MULTI_SPACE_RE.replace_all(&clean, " ").trim().to_string();
    if provider_short_label.is_empty() {
        clean
    } else {
        format!("{clean} ({provider_short_label})")
    }
}
