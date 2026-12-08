//! Unified multi-provider ACP model catalog assembly, fingerprinting, and T3 Registry bounding.
//!
//! Pipeline:
//! 1. Load live/cached `jcode provider list` and `jcode model list` routes, encoding `OpenRouter/<Pin>`
//!    as `openrouter:<model>@<pin>` and separating API-key vs OAuth dual-auth (`anthropic-api`/`openai-api`).
//! 2. Group Antigravity effort-suffixed slugs into shared `variants` while keeping `gpt-oss-*` standalone.
//! 3. Omit static `_meta.reasoningEfforts` when a model exposes multiple providers so T3 probes `Provider`/`Account`.
//! 4. Bound exposed model lists to `T3_ACP_MAX_MODELS` (`256`) while retaining the active model ID.

// Ref: refs/jcode/master/src/cli/commands/model_routes.rs (OpenRouter/<Subprovider>)
// Ref: refs/jcode/master/src/cli/commands.rs (ModelListReport, ModelListRouteReport)
// Ref: refs/jcode/master/crates/jcode-provider-core/src/reasoning.rs (split_antigravity_model_effort, gpt-oss-* exclusion)
// Ref: refs/jcode/master/crates/jcode-base/src/provider/mod.rs (MultiProvider::set_model, <model>@<pin>)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/learnedModelOptions.ts (acpRegistryModelsToDiscover)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/probe.ts (normalizeModels, MAX_MODELS=256)

use crate::accounts::discovery::natural_cmp;
use crate::acp::labels::{
    EFFORT_SORT_ORDER, EFFORT_SUFFIX_RE, PREFERRED_EFFORT_ORDER, compare_model_names,
    extract_bare_model_slug, format_effort_label, is_excluded_model, normalize_merge_key,
};
use crate::acp::types::{
    CatalogCachePayload, JcodeModelRoute, ModelCatalog, ModelReasoningMeta, ProviderRoute,
    ReasoningOptionInfo, RouteMatchHit, T3_ACP_MAX_ID_LENGTH, T3_ACP_MAX_MODELS, T3ReasoningSpec,
    UnifiedModelEntry,
};
use crate::core::config::{
    AcpConfig, CatalogFingerprintParams, compute_catalog_fingerprint, read_acp_config,
};
use crate::core::model_names::{
    ModelNameResolver, create_model_name_resolver, format_model_display_name,
    get_models_dev_cache_path,
};
use crate::core::paths::{AppPaths, atomic_write_json_pretty, unix_millis_now};
use crate::core::providers::{
    JcodeProviderInfo, ProviderRegistry, build_provider_registry, filter_and_order_providers,
    get_provider_menu_label, load_jcode_providers, resolve_provider_id,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

/// JSON response wrapper returned by `jcode model list --json --no-update`.
#[derive(Deserialize)]
struct ModelListResponse {
    /// Optional array of model/provider routes reported by the J-Code CLI.
    routes: Option<Vec<JcodeModelRoute>>,
}

/// Atomically persists the live model routes, provider metadata, and catalog fingerprint to disk.
fn write_catalog_cache(
    cache_path: &Path,
    routes: &[JcodeModelRoute],
    providers: &[JcodeProviderInfo],
    fingerprint: &str,
) {
    let payload = CatalogCachePayload {
        fingerprint: fingerprint.to_string(),
        cached_at: unix_millis_now(),
        routes: routes.to_vec(),
        providers: providers.to_vec(),
    };
    let _ = atomic_write_json_pretty(cache_path, &payload);
}

/// Invokes `jcode model list --json --no-update` and parses its available model routes.
///
/// Returns an empty list if spawning fails, the process exits non-zero, or stdout is invalid JSON.
fn fetch_jcode_model_routes(
    jcode_bin: &str,
    env_pairs: &[(String, String)],
) -> Vec<JcodeModelRoute> {
    let mut cmd = Command::new(jcode_bin);
    cmd.args(["model", "list", "--json", "--no-update"]);
    for (k, v) in env_pairs {
        cmd.env(k, v);
    }
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    serde_json::from_slice::<ModelListResponse>(&out.stdout)
        .ok()
        .and_then(|p| p.routes)
        .unwrap_or_default()
}

/// Spawns a detached background thread to refresh an expired catalog cache without blocking startup.
///
/// Only overwrites `cache_path` when `jcode model list` returns at least one route.
fn refresh_catalog_cache_async(
    cache_path: std::path::PathBuf,
    fingerprint: String,
    jcode_bin: String,
    env_pairs: Vec<(String, String)>,
) {
    std::thread::spawn(move || {
        let routes = fetch_jcode_model_routes(&jcode_bin, &env_pairs);
        if !routes.is_empty() {
            let providers = load_jcode_providers(&jcode_bin, &env_pairs);
            write_catalog_cache(&cache_path, &routes, &providers, &fingerprint);
        }
    });
}

/// Assembled catalog state, resolved ACP configuration, display-name resolver, and provider registry.
pub struct LoadedCatalogBundle {
    /// Unified, indexed model catalog ready for ACP `availableModels` and routing lookups.
    pub catalog: ModelCatalog,
    /// Effective ACP configuration (persisted `acp-config.json` merged with runtime env overrides).
    pub acp_config: AcpConfig,
    /// Three-layer model display-name resolver (`T3` caches, `models.dev`, and `J-Code` caches).
    pub name_resolver: ModelNameResolver,
    /// Canonical provider metadata and alias lookup table built from live and builtin providers.
    pub provider_registry: ProviderRegistry,
}

/// Loads, normalizes, merges, and indexes the multi-provider J-Code model catalog for T3 Code.
///
/// Cache behavior:
/// - Reads `model_catalog_cache_path` when `bypass_cache` is `false` and the SHA-256 catalog
///   fingerprint matches; if `cached_at` exceeds `cache_ttl_ms`, serves the cached snapshot
///   immediately and triggers `refresh_catalog_cache_async` in the background.
/// - On cache miss or `bypass_cache`, queries `jcode provider list` and `jcode model list`
///   synchronously and writes the updated cache when non-empty routes are returned.
///
/// Route normalization and merging:
/// - Separates `OpenRouter/<Pin>` subprovider pins into explicit `"openrouter:<model>@<pin>"`
///   targets (while skipping empty/`auto` pins or already-pinned `@` slugs) and folds the
///   catalog prefix to `"openrouter"`.
/// - Splits dual-auth routes (`method` containing `"api"`) into `"anthropic-api"` / `"openai-api"`.
/// - Collapses Antigravity effort-suffixed slugs (excluding `gpt-oss-*`) into shared `variants`
///   and chooses a default route via `PREFERRED_EFFORT_ORDER`.
/// - Merges cross-provider equivalents via `normalize_merge_key` while disambiguating
///   same-provider collisions under `"<prefix>/<default_raw>"`.
pub fn load_catalog(
    paths: &AppPaths,
    bypass_cache: bool,
    jcode_cli_env: &[(String, String)],
    model_catalog_cache_path: &Path,
    cache_ttl_ms: u64,
) -> LoadedCatalogBundle {
    let acp_config = read_acp_config(&paths.jcode_dir);
    let name_resolver =
        create_model_name_resolver(&paths.jcode_dir, &paths.t3_dir, Some(&paths.appdata));

    let mdev_path = get_models_dev_cache_path(&paths.jcode_dir);
    let fingerprint = compute_catalog_fingerprint(&CatalogFingerprintParams {
        jcode_bin: Path::new(&paths.jcode_bin),
        jcode_dir: &paths.jcode_dir,
        t3_dir: &paths.t3_dir,
        models_dev_cache_path: &mdev_path,
    });

    let mut routes: Vec<JcodeModelRoute> = Vec::new();
    let mut live_providers: Vec<JcodeProviderInfo> = Vec::new();
    let mut cache_hit = false;

    // Fast-path: reuse cached catalog when the environment fingerprint still matches; refresh
    // asynchronously in the background if the cached snapshot is older than `cache_ttl_ms`.
    if !bypass_cache
        && let Ok(content) = fs::read_to_string(model_catalog_cache_path)
        && let Ok(cached) = serde_json::from_str::<CatalogCachePayload>(&content)
        && !cached.routes.is_empty()
        && cached.fingerprint == fingerprint
    {
        routes = cached.routes;
        live_providers = cached.providers;
        cache_hit = true;
        if unix_millis_now().saturating_sub(cached.cached_at) > cache_ttl_ms {
            refresh_catalog_cache_async(
                model_catalog_cache_path.to_path_buf(),
                fingerprint.clone(),
                paths.jcode_bin.clone(),
                jcode_cli_env.to_vec(),
            );
        }
    }

    // Cache miss or forced bypass (`/reload`, `/clear`, `/provider`): query J-Code CLI live.
    if !cache_hit {
        live_providers = load_jcode_providers(&paths.jcode_bin, jcode_cli_env);
        routes = fetch_jcode_model_routes(&paths.jcode_bin, jcode_cli_env);
        if !routes.is_empty() {
            write_catalog_cache(
                model_catalog_cache_path,
                &routes,
                &live_providers,
                &fingerprint,
            );
        }
    }

    let provider_registry = build_provider_registry(&live_providers);
    let mut by_provider_id: HashMap<String, Vec<String>> = HashMap::new();
    let mut provider_display_names: HashMap<String, String> = HashMap::new();
    let mut provider_prefixes: HashSet<String> = provider_registry.by_id.keys().cloned().collect();

    for r in routes {
        if r.available != Some(true) {
            continue;
        }
        let (Some(model), Some(provider)) = (r.model, r.provider) else {
            continue;
        };
        if model.is_empty() || provider.is_empty() {
            continue;
        }
        // Encode `OpenRouter/<Pin>` subprovider pins into an explicit `openrouter:<model>@<pin>`
        // target while keeping the provider menu collapsed under the single `"openrouter"` ID.
        let mut route_target = None;
        let mut display_provider = provider.clone();
        let mut prefix = if let Some((head, tail)) = provider.split_once('/')
            && head.trim().eq_ignore_ascii_case("openrouter")
        {
            let pin = tail.trim();
            if !pin.is_empty() && !pin.eq_ignore_ascii_case("auto") && !model.contains('@') {
                route_target = Some(format!("openrouter:{model}@{pin}"));
            }
            display_provider = "OpenRouter".to_string();
            "openrouter".to_string()
        } else {
            resolve_provider_id(&provider, &provider_registry)
        };
        // Distinguish API-key routes from OAuth subscriptions on dual-auth providers.
        if let Some(method_str) = r.method.as_deref() {
            let method_lower = method_str.to_ascii_lowercase();
            if prefix == "claude" && method_lower.contains("api") {
                prefix = "anthropic-api".to_string();
                display_provider = "Anthropic API".to_string();
            } else if prefix == "openai" && method_lower.contains("api") {
                prefix = "openai-api".to_string();
                display_provider = "OpenAI API".to_string();
            }
        }
        if prefix.is_empty() {
            continue;
        }
        provider_prefixes.insert(prefix.clone());
        provider_display_names
            .entry(prefix.clone())
            .or_insert(display_provider);
        if is_excluded_model(&model) {
            continue;
        }
        // Carry explicit `openrouter:<model>@<pin>` targets through `by_provider_id` using `\0`
        // (guaranteed absent from model IDs) so non-Antigravity normalization preserves the pin.
        let encoded = match route_target {
            Some(tgt) => format!("{model}\u{0}{tgt}"),
            None => model,
        };
        let list = by_provider_id.entry(prefix).or_default();
        if !list.contains(&encoded) {
            list.push(encoded);
        }
    }

    let all_discovered_providers: Vec<String> = by_provider_id.keys().cloned().collect();
    let ordered_provider_ids = filter_and_order_providers(&all_discovered_providers, &acp_config);

    let mut models_by_provider: HashMap<String, (String, usize)> = HashMap::new();
    let mut unified_by_key: HashMap<String, UnifiedModelEntry> = HashMap::new();

    // Merge routes across providers via `normalize_merge_key`; if two distinct raw models from
    // the same provider collapse onto one key, split the newcomer into `<prefix>/<default_raw>`.
    let add_route_to_unified = |unified_by_key: &mut HashMap<String, UnifiedModelEntry>,
                                prefix: &str,
                                bare_slug: &str,
                                route: ProviderRoute| {
        let base_key = normalize_merge_key(bare_slug);
        let mut entry_key = base_key.clone();
        let mut is_collision = false;
        if let Some(existing) = unified_by_key.get(&base_key)
            && existing
                .providers
                .iter()
                .any(|p| p.provider_id == prefix && p.default_raw != route.default_raw)
        {
            entry_key = format!("{prefix}:{}", route.default_raw.to_ascii_lowercase());
            is_collision = true;
        }
        let entry = unified_by_key
            .entry(entry_key.clone())
            .or_insert_with(|| UnifiedModelEntry {
                id: if is_collision {
                    format!("{prefix}/{}", route.default_raw)
                } else {
                    bare_slug.to_string()
                },
                name: String::new(),
                primary_provider: prefix.to_string(),
                providers: Vec::new(),
                entry_key,
            });
        // Prefer dotted version notation (e.g. `claude-sonnet-4.5` over `claude-sonnet-4-5`) for the exposed ID.
        if !is_collision && !entry.id.contains('.') && bare_slug.contains('.') {
            entry.id = bare_slug.to_string();
        }
        entry.providers.push(route);
    };

    for prefix in &ordered_provider_ids {
        let provider_display_name = provider_display_names
            .get(prefix)
            .cloned()
            .or_else(|| {
                provider_registry
                    .by_id
                    .get(prefix)
                    .map(|p| p.display_name.clone())
            })
            .unwrap_or_else(|| prefix.clone());
        let provider_label = get_provider_menu_label(
            prefix,
            Some(&provider_registry),
            Some(&provider_display_name),
        );
        let models = by_provider_id.get(prefix).cloned().unwrap_or_default();

        if prefix == "antigravity" {
            /// Temporary accumulator grouping Antigravity effort-suffixed slugs by base model name.
            struct AgGroup {
                /// Map from lowercase effort level (e.g. `"medium"`, `"high"`) to raw Antigravity slug.
                variants: HashMap<String, String>,
                /// Un-suffixed or standalone model slug (including `gpt-oss-*` models with `-medium` in their upstream name).
                standalone: Option<String>,
            }
            let mut groups: HashMap<String, AgGroup> = HashMap::new();
            for raw in models {
                if let Some(caps) = EFFORT_SUFFIX_RE.captures(&raw)
                    && !caps[1].to_ascii_lowercase().starts_with("gpt-oss-")
                {
                    let base = caps[1].to_string();
                    let effort = caps[2].to_string();
                    let grp = groups.entry(base).or_insert_with(|| AgGroup {
                        variants: HashMap::new(),
                        standalone: None,
                    });
                    grp.variants.insert(effort, raw);
                } else {
                    let grp = groups.entry(raw.clone()).or_insert_with(|| AgGroup {
                        variants: HashMap::new(),
                        standalone: None,
                    });
                    grp.standalone = Some(raw);
                }
            }
            let mut sorted_groups: Vec<(String, AgGroup)> = groups.into_iter().collect();
            sorted_groups.sort_by(|(a, _), (b, _)| compare_model_names(a, b));
            models_by_provider.insert(prefix.clone(), (provider_display_name, sorted_groups.len()));

            for (base, info) in sorted_groups {
                let mut default_raw = info.standalone.clone();
                if !info.variants.is_empty() {
                    for eff in PREFERRED_EFFORT_ORDER {
                        if let Some(found) = info.variants.get(*eff) {
                            default_raw = Some(found.clone());
                            break;
                        }
                    }
                    if default_raw.is_none() {
                        default_raw = info.variants.values().next().cloned();
                    }
                }
                let Some(default_raw) = default_raw else {
                    continue;
                };
                let v_map = if !info.variants.is_empty() {
                    Some(
                        info.variants
                            .iter()
                            .map(|(eff, raw_var)| (eff.clone(), format!("{prefix}:{raw_var}")))
                            .collect::<HashMap<_, _>>(),
                    )
                } else {
                    None
                };
                let mut raw_slugs = Vec::new();
                if let Some(st) = info.standalone {
                    raw_slugs.push(st);
                }
                raw_slugs.extend(info.variants.into_values());

                add_route_to_unified(
                    &mut unified_by_key,
                    prefix,
                    &base,
                    ProviderRoute {
                        provider_id: prefix.clone(),
                        provider_label: provider_label.clone(),
                        jcode_target: format!("{prefix}:{default_raw}"),
                        default_raw,
                        variants: v_map,
                        raw_slugs,
                    },
                );
            }
        } else {
            let mut decoded: Vec<(String, Option<String>)> = models
                .into_iter()
                .map(|entry| match entry.split_once('\u{0}') {
                    Some((raw, tgt)) => (raw.to_string(), Some(tgt.to_string())),
                    None => (entry, None),
                })
                .collect();
            decoded.sort_by(|(a, _), (b, _)| compare_model_names(a, b));
            models_by_provider.insert(prefix.clone(), (provider_display_name, decoded.len()));
            for (raw, explicit_target) in decoded {
                let bare = extract_bare_model_slug(&raw).to_string();
                let jcode_target = explicit_target.unwrap_or_else(|| format!("{prefix}:{raw}"));
                add_route_to_unified(
                    &mut unified_by_key,
                    prefix,
                    &bare,
                    ProviderRoute {
                        provider_id: prefix.clone(),
                        provider_label: provider_label.clone(),
                        jcode_target,
                        default_raw: raw.clone(),
                        variants: None,
                        raw_slugs: vec![raw],
                    },
                );
            }
        }
    }

    // Populate display names before sorting so the exposed menu sorts directly by user-visible
    // model name (`family` A->Z, newest version first, canonical base before tagged variants)
    // across all providers, breaking ties with `natural_cmp(&a.id, &b.id)`.
    // `ordered_provider_ids` still dictates each model's `primary_provider` and `Provider` menu order.
    let mut exposed_list: Vec<UnifiedModelEntry> = unified_by_key.into_values().collect();
    for entry in &mut exposed_list {
        let display_slug = if entry.id.contains('/') && !entry.entry_key.contains(':') {
            extract_bare_model_slug(&entry.id)
        } else {
            entry.id.as_str()
        };
        entry.name = format_model_display_name(display_slug, Some(&name_resolver));
    }
    exposed_list.sort_by(|a, b| {
        compare_model_names(&a.name, &b.name).then_with(|| natural_cmp(&a.id, &b.id))
    });

    // Pick the first model belonging to the highest-ranked configured provider so `"default"`
    // fallback does not land on an unrelated alphabetically-first model (e.g. `Beam Contributor`).
    let default_model_id = ordered_provider_ids
        .iter()
        .find_map(|provider_id| {
            exposed_list
                .iter()
                .find(|entry| entry.primary_provider == *provider_id)
                .map(|entry| entry.id.clone())
        })
        .or_else(|| exposed_list.first().map(|entry| entry.id.clone()));

    // Build reverse-lookup indexes covering exact/lowercase exposed IDs, raw slugs, and bare slugs.
    let mut model_by_id = HashMap::new();
    let mut route_by_provider_and_raw = HashMap::new();
    let mut raw_bare_to_exposed = HashMap::new();

    for entry in &exposed_list {
        model_by_id.insert(entry.id.clone(), entry.clone());
        model_by_id.insert(entry.id.to_ascii_lowercase(), entry.clone());
        model_by_id
            .entry(entry.entry_key.clone())
            .or_insert_with(|| entry.clone());
        raw_bare_to_exposed
            .entry(entry.id.clone())
            .or_insert_with(|| entry.id.clone());
        raw_bare_to_exposed
            .entry(entry.id.to_ascii_lowercase())
            .or_insert_with(|| entry.id.clone());

        for route in &entry.providers {
            let hit = RouteMatchHit {
                exposed_id: entry.id.clone(),
                provider_id: route.provider_id.clone(),
                route: route.clone(),
            };
            route_by_provider_and_raw
                .insert(format!("{}:{}", route.provider_id, entry.id), hit.clone());
            route_by_provider_and_raw
                .insert(format!("{}/{}", route.provider_id, entry.id), hit.clone());
            route_by_provider_and_raw.insert(
                format!("{}:{}", route.provider_id, entry.id.to_ascii_lowercase()),
                hit.clone(),
            );
            route_by_provider_and_raw.insert(
                format!("{}/{}", route.provider_id, entry.id.to_ascii_lowercase()),
                hit.clone(),
            );

            for raw_slug in &route.raw_slugs {
                route_by_provider_and_raw
                    .insert(format!("{}:{raw_slug}", route.provider_id), hit.clone());
                route_by_provider_and_raw
                    .insert(format!("{}/{raw_slug}", route.provider_id), hit.clone());
                route_by_provider_and_raw.insert(
                    format!("{}:{}", route.provider_id, raw_slug.to_ascii_lowercase()),
                    hit.clone(),
                );
                route_by_provider_and_raw.insert(
                    format!("{}/{}", route.provider_id, raw_slug.to_ascii_lowercase()),
                    hit.clone(),
                );

                raw_bare_to_exposed
                    .entry(raw_slug.clone())
                    .or_insert_with(|| entry.id.clone());
                raw_bare_to_exposed
                    .entry(raw_slug.to_ascii_lowercase())
                    .or_insert_with(|| entry.id.clone());
                let bare = extract_bare_model_slug(raw_slug);
                if !bare.is_empty() {
                    raw_bare_to_exposed
                        .entry(bare.to_string())
                        .or_insert_with(|| entry.id.clone());
                    raw_bare_to_exposed
                        .entry(bare.to_ascii_lowercase())
                        .or_insert_with(|| entry.id.clone());
                }
            }
        }
    }

    LoadedCatalogBundle {
        catalog: ModelCatalog {
            exposed_list,
            default_model_id,
            model_by_id,
            route_by_provider_and_raw,
            raw_bare_to_exposed,
            provider_prefixes,
            models_by_provider,
            all_discovered_providers,
        },
        acp_config,
        name_resolver,
        provider_registry,
    }
}

/// Formats a human-readable display name for `exposed_id`, preferring cached `ModelCatalog` entries
/// and falling back to `format_model_display_name` on the bare slug.
pub fn format_exposed_model_name(
    exposed_id: &str,
    catalog: &ModelCatalog,
    name_resolver: &ModelNameResolver,
) -> String {
    let trimmed = exposed_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(entry) = catalog
        .model_by_id
        .get(trimmed)
        .or_else(|| catalog.model_by_id.get(&trimmed.to_ascii_lowercase()))
        && !entry.name.is_empty()
    {
        return entry.name.clone();
    }
    format_model_display_name(extract_bare_model_slug(trimmed), Some(name_resolver))
}

/// Validates an opaque ACP identifier (`modelId`, command name, or option ID), returning `Some(value)`
/// only when it is non-empty, has no leading/trailing whitespace, and fits within `max_len` bytes.
pub fn bounded_opaque_id(value: &str, max_len: usize) -> Option<&str> {
    if !value.is_empty() && value == value.trim() && value.len() <= max_len {
        Some(value)
    } else {
        None
    }
}

// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/probe.ts (normalizeModels)
/// Caps serialized ACP model lists to `T3_ACP_MAX_MODELS` (`256`) and drops invalid IDs exceeding
/// `T3_ACP_MAX_ID_LENGTH` (`128`), guaranteeing `current_model_id` survives truncation.
pub fn bound_models_for_t3(
    models: Vec<serde_json::Value>,
    id_key: &str,
    current_model_id: &str,
) -> Vec<serde_json::Value> {
    bound_models_for_t3_with_limit(models, id_key, current_model_id, T3_ACP_MAX_MODELS)
}

/// Caps serialized ACP model lists to `max_models` while retaining `current_model_id` and
/// dropping invalid IDs exceeding `T3_ACP_MAX_ID_LENGTH` (`128`).
pub fn bound_models_for_t3_with_limit(
    models: Vec<serde_json::Value>,
    id_key: &str,
    current_model_id: &str,
    max_models: usize,
) -> Vec<serde_json::Value> {
    let limit = max_models.max(1);
    let mut seen = HashSet::new();
    let mut bounded = Vec::new();
    let mut current_candidate: Option<serde_json::Value> = None;

    for item in models {
        let Some(id) = item
            .get(id_key)
            .and_then(|v| v.as_str())
            .and_then(|s| bounded_opaque_id(s, T3_ACP_MAX_ID_LENGTH))
            .map(str::to_string)
        else {
            continue;
        };
        if !current_model_id.is_empty() && id == current_model_id && current_candidate.is_none() {
            current_candidate = Some(item.clone());
        }
        if bounded.len() < limit && seen.insert(id) {
            bounded.push(item);
        }
    }

    // Preserve the active model at the final slot if it fell past the cutoff.
    if !current_model_id.is_empty()
        && bounded.len() == limit
        && !seen.contains(current_model_id)
        && let Some(cur_item) = current_candidate
    {
        bounded[limit - 1] = cur_item;
    }
    bounded
}

/// Resolves the T3 `subProvider` group label for `entry`'s primary provider, if any.
pub fn model_subprovider_label(
    entry: &UnifiedModelEntry,
    registry: &ProviderRegistry,
) -> Option<String> {
    let prov = entry.primary_provider.trim();
    if prov.is_empty() {
        return None;
    }
    let label = get_provider_menu_label(prov, Some(registry), None);
    let trimmed = label.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Computes optional static `_meta` reasoning metadata for an `availableModels` entry.
///
/// Whenever `entry.providers` is non-empty (all live multi-provider catalog entries), this
/// intentionally returns `None` so T3 Code probes models dynamically and discovers per-model
/// `Provider` (and `Account`) config options instead of short-circuiting on static metadata.
/// When `entry.providers` is empty, falls back to T3's cached `T3ReasoningSpec` (filtered by
/// `advertised_jcode_effort_options`) and then to `advertised_jcode_effort_options` directly.
pub fn build_model_reasoning_meta(
    entry: &UnifiedModelEntry,
    t3_model_reasoning_map: &HashMap<String, T3ReasoningSpec>,
    advertised_jcode_effort_options: &[ReasoningOptionInfo],
    current_effort: &str,
) -> Option<ModelReasoningMeta> {
    if !entry.providers.is_empty() {
        // Omit static _meta so T3 Code probes models and discovers per-model `Provider` (+ `Account`)
        return None;
    }

    let bare_slug = extract_bare_model_slug(&entry.id).to_ascii_lowercase();
    if let Some(v_map) = entry.providers.first().and_then(|p| p.variants.as_ref())
        && !v_map.is_empty()
    {
        let mut keys: Vec<String> = v_map.keys().cloned().collect();
        keys.sort_by(|a, b| {
            let ia = EFFORT_SORT_ORDER.iter().position(|x| *x == a).unwrap_or(99);
            let ib = EFFORT_SORT_ORDER.iter().position(|x| *x == b).unwrap_or(99);
            ia.cmp(&ib).then_with(|| a.cmp(b))
        });
        let default_val = PREFERRED_EFFORT_ORDER
            .iter()
            .find(|e| v_map.contains_key(**e))
            .map(|e| (*e).to_string())
            .unwrap_or_else(|| keys[0].clone());
        return Some(ModelReasoningMeta {
            supports_reasoning_effort: true,
            reasoning_effort: Some(default_val),
            reasoning_efforts: Some(
                keys.into_iter()
                    .map(|k| ReasoningOptionInfo {
                        label: format_effort_label(&k, None),
                        value: k,
                    })
                    .collect(),
            ),
        });
    }

    if let Some(cached) = t3_model_reasoning_map
        .get(&bare_slug)
        .or_else(|| t3_model_reasoning_map.get(&entry.id.to_ascii_lowercase()))
    {
        if !cached.supports {
            return Some(ModelReasoningMeta {
                supports_reasoning_effort: false,
                reasoning_effort: None,
                reasoning_efforts: None,
            });
        }
        let filtered: Vec<ReasoningOptionInfo> = if !advertised_jcode_effort_options.is_empty() {
            let allowed: HashSet<&str> = advertised_jcode_effort_options
                .iter()
                .map(|o| o.value.as_str())
                .collect();
            let f: Vec<_> = cached
                .levels
                .iter()
                .filter(|l| allowed.contains(l.value.as_str()))
                .cloned()
                .collect();
            if f.is_empty() {
                cached.levels.clone()
            } else {
                f
            }
        } else {
            cached.levels.clone()
        };
        let default_val = if filtered.iter().any(|l| l.value == cached.default_value) {
            cached.default_value.clone()
        } else {
            filtered[0].value.clone()
        };
        return Some(ModelReasoningMeta {
            supports_reasoning_effort: true,
            reasoning_effort: Some(default_val),
            reasoning_efforts: Some(filtered),
        });
    }

    if !advertised_jcode_effort_options.is_empty() {
        let default_val = advertised_jcode_effort_options
            .iter()
            .find(|o| o.value == current_effort)
            .unwrap_or(&advertised_jcode_effort_options[0])
            .value
            .clone();
        return Some(ModelReasoningMeta {
            supports_reasoning_effort: true,
            reasoning_effort: Some(default_val),
            reasoning_efforts: Some(advertised_jcode_effort_options.to_vec()),
        });
    }

    None
}
