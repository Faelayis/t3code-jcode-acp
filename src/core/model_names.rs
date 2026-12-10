//! Three-layer model display-name resolution and dynamic token casing:
//! 1. Local T3 caches (`caches/*.json`, `userdata/model-manifest.json` including `aliases`)
//! 2. Cached `models.dev` registry (`24h` TTL)
//! 3. Local J-Code provider caches + casing heuristics inferred from known brand tokens

use crate::core::config::AcpConfig;
use crate::core::paths::{atomic_write_json_pretty, env_with_fallback, unix_millis_now};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// Default upstream `models.dev` catalog endpoint queried by `refresh_models_dev_cache`.
pub const DEFAULT_MODELS_DEV_URL: &str = "https://models.dev/models.json";
/// Maximum age (`24` hours in milliseconds) before `models-dev-names-cache.json` triggers a background refresh.
pub const MODELS_DEV_CACHE_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Cached `models.dev` model display-name index and learned brand token casings stored at
/// `<jcode_dir>/models-dev-names-cache.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsDevNameCache {
    /// Unix epoch timestamp (milliseconds) when the registry payload was last fetched.
    pub fetched_at: u64,
    /// Map of normalized model slug/ID keys (bare, slash-prefixed, and dot-to-hyphen variants) to clean display names.
    pub names: HashMap<String, String>,
    /// Map of lowercase tokens (e.g. `"glm"`, `"deepseek"`) to canonical cased spellings extracted from `names`.
    #[serde(default)]
    pub token_casing: HashMap<String, String>,
}

/// Three-layer lookup index used by `format_model_display_name` to turn raw model slugs into clean UI names.
///
/// Lookup priority runs `t3_names` (Layer 1) -> `models_dev_names` (Layer 2) -> `jcode_names` (Layer 3),
/// before falling back to heuristic formatting powered by `token_casing`.
#[derive(Debug, Clone)]
pub struct ModelNameResolver {
    /// Layer 1 display names harvested from local T3 provider caches and `userdata/model-manifest.json`.
    pub t3_names: HashMap<String, String>,
    /// Layer 2 display names loaded from the cached `models.dev` registry (`models-dev-names-cache.json`).
    pub models_dev_names: HashMap<String, String>,
    /// Layer 3 display names loaded from J-Code local model caches (`~/.jcode/cache/*_models.json`).
    pub jcode_names: HashMap<String, String>,
    /// Combined token-casing dictionary seeded with built-in brand tokens and enriched from `models.dev` + local caches.
    pub token_casing: HashMap<String, String>,
}

/// Returns the built-in seed dictionary mapping lowercase brand/technical tokens to canonical casing
/// (e.g. `"glm"` -> `"GLM"`, `"deepseek"` -> `"DeepSeek"`, `"sealion"` -> `"SEA-LION"`).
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

/// Common trailing variant suffixes stripped when attempting base-model lookup during fallback formatting
/// (e.g. `"claude-sonnet-4-5-thinking"` -> look up `"claude-sonnet-4-5"`, then append `"Thinking"`).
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

/// Matches leading vendor prefixes such as `"Anthropic: "` or `"OpenAI: "` in registry names.
static VENDOR_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^:]{2,36}:\s+").expect("valid regex"));
/// Matches trailing `"(latest)"` markers stripped during registry display-name normalization.
static LATEST_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*\(latest\)\s*$").expect("valid regex"));
/// Collapses consecutive whitespace runs into a single ASCII space.
static MULTI_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s{2,}").expect("valid regex"));
/// Matches OpenAI o-series lowercase identifiers (`o1`, `o3-mini`, `o4.1`) that are valid even in all-lowercase.
static O_SERIES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^o\d+(?:\b|[-.])").expect("valid regex"));
/// Matches an alphabetic brand stem fused with a numeric version (e.g. `Qwen3`, `Llama3.3`).
static ALPHA_STEM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z]{2,14})\d+(?:\.\d+)*$").expect("valid regex"));
/// Matches a trailing parenthetical suffix so `format_model_with_provider_label` can unwrap it before adding `(<provider>)`.
static TRAILING_PAREN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\(([^()]+)\)\s*$").expect("valid regex"));
/// Matches inline `[tag]` suffixes (such as `[free]` or `[reasoning]`) preserved across name formatting.
static BRACKET_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").expect("valid regex"));
/// Splits a combined `<letters><version>` token (such as `"gpt4.1"` or `"o3"`) into stem and version captures.
static STEM_VER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z]+)(\d+(?:\.\d+)*)$").expect("valid regex"));

/// Returns the cache file path `<jcode_dir>/models-dev-names-cache.json`.
pub fn get_models_dev_cache_path(jcode_dir: &Path) -> PathBuf {
    jcode_dir.join("models-dev-names-cache.json")
}

/// Normalizes a raw display name from T3, `models.dev`, or J-Code into a clean UI label.
///
/// Replaces `'_'` with spaces, strips leading `"<Vendor>: "` prefixes and trailing `"(latest)"`,
/// collapses extra spaces, and rejects purely lowercase slug-like strings unless they match
/// `O_SERIES_RE` (`o1`/`o3`/`o4`...) so raw unformatted IDs do not override heuristic title-casing.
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

    // Reject unformatted lowercase slugs (while keeping OpenAI `o1`/`o3` names) so callers fall back
    // to dynamic token casing rather than displaying raw lowercase identifiers.
    if name == name.to_lowercase()
        && name.chars().any(|c| c.is_ascii_alphabetic())
        && !O_SERIES_RE.is_match(&name)
    {
        return String::new();
    }
    name
}

/// Returns `true` if `token` exhibits mixed camel/Pascal casing (a lowercase-to-uppercase
/// transition or two uppercase letters separated by lowercase characters, e.g. `DeepSeek`, `OpenAI`).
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
    // Check pattern `[A-Z].*[a-z].*[A-Z]`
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

/// Learns canonical brand/acronym spellings from a corpus of clean model display names.
///
/// Splits each name on delimiters, counts occurrences of uppercase acronyms (2..=8 chars),
/// mixed-camel tokens (`DeepSeek`, `MiniMax`), and capitalized stems preceding version digits
/// (`Qwen3` -> `Qwen`), and selects the most frequent spelling for each lowercase key.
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

/// Indexes `raw_slug` -> `clean_name` under full, dot-to-hyphen, and bare (after final `'/'`) keys.
///
/// Full keys overwrite earlier entries while bare keys use `or_insert_with` so vendor-qualified
/// duplicates do not clobber already-recorded bare names.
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

// Ref: refs/t3code/main/apps/server/src/provider/ModelManifest.ts (ModelManifestEntrySchema, ModelManifestEnvelopeSchema)
// Ref: refs/t3code/main/apps/server/src/provider/providerStatusCache.ts (caches/<instanceId>.json)
/// Lenient raw model entry deserialized from T3 provider caches, `model-manifest.json`, and J-Code caches.
#[derive(Deserialize)]
struct ModelEntryRaw {
    /// Primary identifier (preferred by J-Code caches when `prefer_id` is `true`).
    id: Option<String>,
    /// Canonical slug (preferred by T3 caches/manifests when `prefer_id` is `false`).
    slug: Option<String>,
    /// Raw human-readable display name before normalization.
    name: Option<String>,
    /// Alternate model slugs/IDs indexed alongside the primary key.
    aliases: Option<Vec<String>>,
}

/// Envelope object containing a `models` array in T3 status caches and wrapped J-Code caches.
#[derive(Deserialize)]
struct ModelsContainer {
    /// Optional list of model entries inside the container.
    models: Option<Vec<ModelEntryRaw>>,
}

/// Top-level JSON wrapper for `<t3_dir>/userdata/model-manifest.json`.
#[derive(Deserialize)]
struct T3ManifestFile {
    /// Inner manifest body keyed by provider ID.
    manifest: Option<T3ManifestBody>,
}

/// Inner `manifest` object mapping provider IDs to their `ModelsContainer`.
#[derive(Deserialize)]
struct T3ManifestBody {
    /// Map from provider identifier to model list container.
    providers: Option<HashMap<String, ModelsContainer>>,
}

/// Populates `map` from a slice of raw model entries, indexing primary slug/ID and all non-empty aliases.
///
/// Entries whose normalized `name` produces an empty string via `clean_registry_display_name` are skipped.
fn index_models_slice(map: &mut HashMap<String, String>, list: &[ModelEntryRaw], prefer_id: bool) {
    for m in list {
        let slug = if prefer_id {
            m.id.as_deref().or(m.slug.as_deref()).unwrap_or("")
        } else {
            m.slug.as_deref().or(m.id.as_deref()).unwrap_or("")
        };
        let clean = m
            .name
            .as_deref()
            .map(clean_registry_display_name)
            .unwrap_or_default();
        if clean.is_empty() {
            continue;
        }
        if !slug.is_empty() {
            index_slug_name(map, slug, &clean);
        }
        if let Some(aliases) = &m.aliases {
            for alias in aliases {
                let trimmed = alias.trim();
                if !trimmed.is_empty() {
                    index_slug_name(map, trimmed, &clean);
                }
            }
        }
    }
}

/// Loads Layer 1 (`t3_names`) and Layer 3 (`jcode_names`) display-name maps from local disk caches.
///
/// Sources scanned:
/// - **Layer 1 (`t3_names`)**: `<t3_dir>/caches/*.json` (skipping `jcode.json`, `acp-auth-*`, and
///   `acp-model-options-*`) plus `<t3_dir>/userdata/model-manifest.json`.
/// - **Layer 3 (`jcode_names`)**: `<jcode_dir>/cache/*_models.json` (both bare JSON arrays and
///   `{ "models": [...] }` objects) and optional `<appdata_dir>/jcode/*_cache.json` files up to `1 MB`.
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
                index_models_slice(&mut t3_names, &models, false);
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
                index_models_slice(&mut t3_names, &models, false);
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
                index_models_slice(&mut jcode_names, &arr, true);
            } else if let Ok(obj) = serde_json::from_str::<ModelsContainer>(&content)
                && let Some(models) = obj.models
            {
                index_models_slice(&mut jcode_names, &models, true);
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
                    index_models_slice(&mut jcode_names, &models, true);
                }
            }
        }
    }

    (t3_names, jcode_names)
}

/// Parses a fetched `models.dev/models.json` payload into `(names, token_casing)`.
///
/// When multiple provider entries share a bare slug, each candidate is scored (`+2` for having
/// no leading `"Vendor: "` prefix and `+1` for lacking a trailing `"(latest)"` tag, breaking ties
/// in favor of the shorter clean name) so canonical entries win over verbose aggregator names.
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
            // Prefer entries whose original label is already clean (no vendor prefix or `(latest)` tag).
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

/// Reads and deserializes `<jcode_dir>/models-dev-names-cache.json`, returning `None` if absent or invalid.
pub fn load_models_dev_cache(jcode_dir: &Path) -> Option<ModelsDevNameCache> {
    let cache_path = get_models_dev_cache_path(jcode_dir);
    let content = fs::read_to_string(cache_path).ok()?;
    let cache: ModelsDevNameCache = serde_json::from_str(&content).ok()?;
    Some(cache)
}

/// Downloads `models.json`, parses clean names and token casings, and atomically writes the cache file.
///
/// URL precedence: explicit `url_override` -> `T3CODE_JCODE_MODELS_DEV_URL` -> legacy
/// `JCODE_MODELS_DEV_URL` -> `DEFAULT_MODELS_DEV_URL`. Returns `None` on HTTP/network failure,
/// invalid JSON, or an empty parsed map (preserving any prior cache on disk untouched).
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

/// Process-wide set of `jcode_dir` paths currently running a background `models.dev` refresh,
/// preventing concurrent duplicate HTTP fetches for the same directory.
static IN_FLIGHT_REFRESHES: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Schedules a non-blocking `models.dev` cache refresh on Tokio if both `config.models_dev_sync`
/// and T3 Code's `enableProviderUpdateChecks` setting are enabled and the cache is stale/missing.
pub fn maybe_background_refresh_models_dev_for_t3(
    config: &AcpConfig,
    jcode_dir: &Path,
    t3_dir: &Path,
) {
    if !crate::core::config::read_t3_provider_update_checks_enabled(t3_dir) {
        return;
    }
    maybe_background_refresh_models_dev(config, jcode_dir);
}

/// Schedules a non-blocking `models.dev` cache refresh on Tokio if enabled and stale/missing.
///
/// Returns immediately when `config.models_dev_sync` is `false`, when a non-empty cache newer
/// than `MODELS_DEV_CACHE_TTL_MS` (`24h`) already exists, or when an in-flight refresh for
/// `jcode_dir` is already active. Uses a `15_000 ms` HTTP timeout.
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

/// Builds a 3-layer `ModelNameResolver` from local T3 caches, the `models.dev` cache, and J-Code caches.
///
/// Token-casing rules are assembled in increasing override order: `seed_token_casing` -> cached
/// `models.dev` token casings -> casings extracted from local J-Code and T3 display names.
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

    // Merge token casings in precedence order: static seeds <- models.dev <- local caches.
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

/// Probes `resolver` layers in order (`t3_names` -> `models_dev_names` -> `jcode_names`),
/// trying full slug, dot-to-hyphen full slug, bare slug, and dot-to-hyphen bare slug at each layer.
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

/// Returns `true` when `word` consists solely of one or more dot-separated ASCII digit segments
/// (e.g. `"4"`, `"3.5"`, `"2.0.1"`).
fn is_numeric_version_token(word: &str) -> bool {
    !word.is_empty()
        && word
            .split('.')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
}

/// Uppercases the first character of a lowercase ASCII token (`"sonnet"` -> `"Sonnet"`).
fn capitalize_first_ascii(lower: &str) -> String {
    let mut chars = lower.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
    }
}

/// Applies heuristic formatting to a single slug token when no registry entry matched.
///
/// Decision rules in order:
/// 1. Pure numeric version tokens (`"4.5"`) stay unchanged.
/// 2. `"v"` + numeric version (`"v3.2"`) becomes `"V3.2"`.
/// 3. Numeric version + `'b'`/`'m'`/`'k'` suffix (`"70b"`, `"128k"`, `"1.5b"`) uppercases the unit (`"70B"`, `"128K"`).
/// 4. Digits + 1..=2 ASCII letters (`"4o"`, `"32a"`) stay lowercase (`"4o"`).
/// 5. Exact lookup in `token_casing` (`"glm"` -> `"GLM"`, `"deepseek"` -> `"DeepSeek"`).
/// 6. Combined `<letters><version>` via `STEM_VER_RE` (`"gpt4.1"` -> `"GPT4.1"`, `"o3"` -> `"O3"`).
/// 7. Existing multi-character all-caps alphanumeric tokens remain unchanged.
/// 8. Otherwise capitalizes the first ASCII character.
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
    // Preserve compact digit+letter model tags such as `4o` or `32e` in lowercase.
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

/// Returns `true` if `s` is a 1- or 2-digit ASCII integer token eligible for dotted version merging.
fn is_short_digits(s: &str) -> bool {
    (1..=2).contains(&s.len()) && s.chars().all(|c| c.is_ascii_digit())
}

/// Formats an unmapped model slug by stripping any `<provider>/` prefix, splitting on `-`/`_`/spaces,
/// joining adjacent 1..=2 digit pairs with `.` (`"4"` + `"5"` -> `"4.5"`), and casing each token.
fn format_with_dynamic_token_casing(slug: &str, token_casing: &HashMap<String, String>) -> String {
    let bare = slug.rfind('/').map(|i| &slug[i + 1..]).unwrap_or(slug);
    let mut merged: Vec<String> = Vec::new();
    for token in bare.split(|c: char| c == '-' || c == '_' || c.is_whitespace()) {
        if token.is_empty() {
            continue;
        }
        // Rejoin hyphenated major-minor version pairs (e.g. `claude-sonnet-4-5` -> `4.5`),
        // while keeping longer numeric date stamps (`20250514`) unmerged.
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

/// Formats a raw model slug via the 3-layer resolver (`T3` -> `models.dev` -> `J-Code` -> dynamic casing),
/// preserving `[tag]` suffixes and trying `head:tail` / modifier-suffix fallback before heuristic title-casing.
///
/// Pipeline:
/// 1. Extract and preserve trailing/inline `[tag]` blocks (`[free]`, `[beta]`, etc.).
/// 2. Look up the base slug in `resolver` (`t3_names` -> `models_dev_names` -> `jcode_names`); if
///    `resolver` is `None`, construct an inline fallback using `seed_token_casing`.
/// 3. If still unmapped and the slug contains a `head:tail` tag without spaces (e.g. `llama3:8b`),
///    resolve/format `head` and `tail` separately and rejoin with `":"`.
/// 4. If still unmapped and the slug ends with `"-<modifier>"` from `MODIFIER_SUFFIXES`, look up
///    the base stem and append the formatted modifier token.
/// 5. Otherwise run `format_with_dynamic_token_casing`, then re-append extracted `[tag]` suffixes.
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

    // Layer 1-3 exact/bare slug lookup.
    let mut formatted_core = lookup_across_layers(&base_without_tags, active_resolver);

    // Fallback A: colon-tagged local/quantized models such as `qwen2.5:14b` or `openrouter/model:free`.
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

    // Fallback B: known trailing `-<modifier>` suffix where the base stem hits a registry layer.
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

    // Fallback C: heuristic token-by-token formatting with learned brand/acronym casing.
    let mut core = formatted_core.unwrap_or_else(|| {
        format_with_dynamic_token_casing(&base_without_tags, &active_resolver.token_casing)
    });

    // Preserve the `Gemini ` family prefix when a provider cache shortens a `gemini-*` slug
    // (e.g. `gemini-pro-orchestrator-argon` -> `"Orchestrator (Argon)"`), so flat model lists
    // keep it identifiable and sorted alongside other Google/Gemini models.
    let bare_slug = base_without_tags
        .rsplit('/')
        .next()
        .unwrap_or(&base_without_tags);
    if bare_slug.to_ascii_lowercase().starts_with("gemini-")
        && !core.to_ascii_lowercase().contains("gemini")
    {
        core = format!("Gemini {core}");
    }

    if tags.is_empty() {
        core
    } else {
        format!("{core} {}", tags.join(" "))
    }
}

/// Appends a compact provider short badge (`"(<provider_short_label>)"`) to a model display name.
///
/// Unwraps any trailing parenthetical qualifier on `display_name` (such as `"Model (Preview)"` ->
/// `"Model Preview"`) so the final string avoids nested or double trailing parentheses. Returns
/// the cleaned name untouched when `provider_short_label` is empty.
pub fn format_model_with_provider_label(display_name: &str, provider_short_label: &str) -> String {
    let clean = TRAILING_PAREN_RE.replace(display_name, " $1");
    let clean = MULTI_SPACE_RE.replace_all(&clean, " ").trim().to_string();
    if provider_short_label.is_empty() {
        clean
    } else {
        format!("{clean} ({provider_short_label})")
    }
}
