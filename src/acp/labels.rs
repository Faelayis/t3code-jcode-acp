use crate::accounts::discovery::natural_cmp;
use crate::acp::types::{ReasoningOptionInfo, T3ReasoningSpec};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

pub const PREFERRED_EFFORT_ORDER: &[&str] = &[
    "medium", "high", "low", "xhigh", "max", "minimal", "xlow", "none", "off",
];

pub const EFFORT_SORT_ORDER: &[&str] = &[
    "none", "off", "minimal", "xlow", "low", "medium", "high", "xhigh", "max",
];

pub const REASONING_OPTION_IDS: &[&str] = &[
    "reasoningEffort",
    "effort",
    "reasoning",
    "reasoning_effort",
    "thinking_level",
    "thought_level",
];

pub fn is_reasoning_option_id(id: &str) -> bool {
    REASONING_OPTION_IDS.contains(&id)
}

pub fn label_abbrev(lower: &str) -> Option<&'static str> {
    match lower {
        "xlow" => Some("Extra Low"),
        "xhigh" => Some("Extra High"),
        "med" => Some("Medium"),
        _ => None,
    }
}

pub static EFFORT_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.*)-(none|off|minimal|xlow|low|medium|high|xhigh|max)$").expect("valid regex")
});
static UNSUPPORTED_REASONING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)reasoning[\s_-]?effort.*not support|does not support reasoning[\s_-]?effort|reasoning[\s_-]?effort.*unsupported").expect("valid regex")
});
static LIKELY_AUTH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(auth|authenticate|authentication|unauthenticated|unauthorized|sign[\s-]?in|log[\s-]?in|oauth|credential|credentials|token|401)\b").expect("valid regex")
});
static BROKEN_PIPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)ACP subprocess closed stdout|broken pipe|EPIPE|os error 32|os error 109|os error 232|pipe is being closed|pipe has been ended|stream closed").expect("valid regex")
});
static FAMILY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-z]+)").expect("valid regex"));
static VER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[-_a-z])(\d+)(?:[.-](\d{1,3}))?(?:$|[-_a-z\[])").expect("valid regex")
});
static CAMEL_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([a-z0-9])([A-Z])").expect("valid regex"));

pub fn is_excluded_model(model: &str) -> bool {
    model.starts_with("tab_") || model.ends_with("-image")
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSortKey {
    pub family: String,
    pub major: i64,
    pub minor: i64,
    pub segment_count: usize,
}

pub fn parse_model_sort_key(raw_name: &str) -> ModelSortKey {
    let lower = raw_name.to_ascii_lowercase();
    let family = FAMILY_RE
        .captures(&lower)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| lower.clone());
    let rest = lower.strip_prefix(&family).unwrap_or(&lower);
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
    let segment_count = lower.split(['-', '[']).filter(|s| !s.is_empty()).count();
    ModelSortKey {
        family,
        major,
        minor,
        segment_count,
    }
}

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

pub fn is_unsupported_reasoning_effort_error(err_obj: &serde_json::Value) -> bool {
    let msg = err_obj
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    UNSUPPORTED_REASONING_RE.is_match(msg)
}

pub fn is_likely_auth_error_message(message: &str) -> bool {
    LIKELY_AUTH_RE.is_match(message)
}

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

#[derive(Deserialize)]
struct T3CacheOption {
    id: Option<String>,
    label: Option<String>,
    #[serde(rename = "isDefault")]
    is_default: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3CacheDescriptor {
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    current_value: Option<String>,
    options: Option<Vec<T3CacheOption>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3CacheCaps {
    option_descriptors: Option<Vec<T3CacheDescriptor>>,
}

#[derive(Deserialize)]
struct T3CacheModel {
    slug: Option<String>,
    capabilities: Option<T3CacheCaps>,
}

#[derive(Deserialize)]
struct T3CacheFile {
    models: Option<Vec<T3CacheModel>>,
}

pub fn load_t3_model_reasoning_map(t3_dir: &Path) -> HashMap<String, T3ReasoningSpec> {
    let mut map = HashMap::new();
    let caches_dir = t3_dir.join("caches");
    let Ok(entries) = fs::read_dir(&caches_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") || name == "jcode.json" {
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
