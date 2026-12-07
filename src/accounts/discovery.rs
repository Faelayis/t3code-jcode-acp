use crate::core::config::AccountSource;
use crate::core::paths::{
    AppPaths, atomic_write_json_pretty, env_with_fallback, sha256_hex, unix_millis_now,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityUsageWindow {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub used_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityUsageLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<bool>,
    pub windows: Vec<AntigravityUsageWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountMode {
    T3,
    Jcode,
}

impl AccountMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            AccountMode::T3 => "t3",
            AccountMode::Jcode => "jcode",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AntigravityAccountOption {
    pub value: String,
    pub mode: AccountMode,
    pub name: String,
    pub description: String,
    pub alias: String,
    pub label: String,
    pub email: String,
    pub hash: String,
    pub instance_id: String,
    pub token_path: PathBuf,
    pub expires_at: u64,
    pub project_id: String,
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveAccountState {
    pub mode: String,
    pub hash: String,
    pub alias: String,
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

impl ActiveAccountState {
    pub fn is_jcode(&self) -> bool {
        self.mode == "jcode"
    }

    pub fn has_identity(&self) -> bool {
        self.is_jcode() || !self.hash.is_empty() || !self.email.is_empty()
    }

    pub fn is_same(&self, other: &Self) -> bool {
        let a_jcode = self.is_jcode();
        let b_jcode = other.is_jcode();
        if a_jcode != b_jcode {
            return false;
        }
        if a_jcode {
            return true;
        }
        if !self.hash.is_empty() && !other.hash.is_empty() {
            return self.hash == other.hash;
        }
        if !self.email.is_empty() && !other.email.is_empty() {
            return self.email.eq_ignore_ascii_case(&other.email);
        }
        false
    }
}

#[derive(Debug, Clone)]
pub struct T3AntigravityCacheMeta {
    pub instance_id: String,
    pub display_name: String,
    pub usage_limits: Option<AntigravityUsageLimits>,
}

pub fn get_t3_acp_model_options_cache_path(t3_dir: &Path, instance_id: &str) -> PathBuf {
    let serialized =
        serde_json::to_string(instance_id).unwrap_or_else(|_| format!("\"{instance_id}\""));
    let hash = sha256_hex(serialized.as_bytes());
    t3_dir
        .join("caches")
        .join(format!("acp-model-options-{hash}.json"))
}

pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.as_bytes();
    let mut ib = b.as_bytes();
    while !ia.is_empty() && !ib.is_empty() {
        if ia[0].is_ascii_digit() && ib[0].is_ascii_digit() {
            let na_end = ia
                .iter()
                .position(|c| !c.is_ascii_digit())
                .unwrap_or(ia.len());
            let nb_end = ib
                .iter()
                .position(|c| !c.is_ascii_digit())
                .unwrap_or(ib.len());
            let na_str = std::str::from_utf8(&ia[..na_end]).unwrap_or("0");
            let nb_str = std::str::from_utf8(&ib[..nb_end]).unwrap_or("0");
            let na: u64 = na_str.parse().unwrap_or(0);
            let nb: u64 = nb_str.parse().unwrap_or(0);
            match na.cmp(&nb) {
                std::cmp::Ordering::Equal => {}
                ord => return ord,
            }
            match na_str.len().cmp(&nb_str.len()) {
                std::cmp::Ordering::Equal => {}
                ord => return ord,
            }
            ia = &ia[na_end..];
            ib = &ib[nb_end..];
        } else {
            let ca = (ia[0] as char).to_ascii_lowercase();
            let cb = (ib[0] as char).to_ascii_lowercase();
            match ca.cmp(&cb) {
                std::cmp::Ordering::Equal => {}
                ord => return ord,
            }
            ia = &ia[1..];
            ib = &ib[1..];
        }
    }
    ia.len().cmp(&ib.len())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3SettingsPartial {
    provider_instances: Option<HashMap<String, T3InstancePartial>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3InstancePartial {
    driver: Option<String>,
    display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3AgCacheFile {
    driver: Option<String>,
    instance_id: Option<String>,
    provider_instance_id: Option<String>,
    display_name: Option<String>,
    usage_limits: Option<AntigravityUsageLimits>,
}

pub fn load_t3_antigravity_cache_meta(t3_dir: &Path) -> HashMap<String, T3AntigravityCacheMeta> {
    let mut by_hash: HashMap<String, T3AntigravityCacheMeta> = HashMap::new();

    let settings_path = t3_dir.join("userdata").join("settings.json");
    if let Ok(content) = fs::read_to_string(&settings_path)
        && let Ok(parsed) = serde_json::from_str::<T3SettingsPartial>(&content)
        && let Some(instances) = parsed.provider_instances
    {
        for (instance_id, cfg) in instances {
            if cfg.driver.as_deref() != Some("antigravity") {
                continue;
            }
            let hash = sha256_hex(instance_id.as_bytes());
            let display_name = cfg
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&instance_id)
                .to_string();
            by_hash.insert(
                hash,
                T3AntigravityCacheMeta {
                    instance_id,
                    display_name,
                    usage_limits: None,
                },
            );
        }
    }

    let caches_dir = t3_dir.join("caches");
    if let Ok(entries) = fs::read_dir(&caches_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("antigravity") || !name.ends_with(".json") {
                continue;
            }
            let Ok(content) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<T3AgCacheFile>(&content) else {
                continue;
            };
            if data.driver.as_deref() != Some("antigravity") {
                continue;
            }
            let instance_id = data
                .instance_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    data.provider_instance_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| name.strip_suffix(".json").unwrap_or(&name))
                .to_string();
            let hash = sha256_hex(instance_id.as_bytes());
            let prev = by_hash.get(&hash);
            let display_name = data
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| prev.map(|p| p.display_name.clone()))
                .unwrap_or_else(|| instance_id.clone());
            let usage_limits = data
                .usage_limits
                .or_else(|| prev.and_then(|p| p.usage_limits.clone()));
            by_hash.insert(
                hash,
                T3AntigravityCacheMeta {
                    instance_id,
                    display_name,
                    usage_limits,
                },
            );
        }
    }

    by_hash
}

pub fn derive_alias(display_name: Option<&str>, email: &str) -> String {
    if let Some(dn) = display_name.map(str::trim).filter(|s| !s.is_empty())
        && let Some(open) = dn.find('(')
        && let Some(close) = dn[open + 1..].find(')')
    {
        let inner = dn[open + 1..open + 1 + close].trim().to_ascii_lowercase();
        if !inner.is_empty() {
            let mut out = String::new();
            let mut last_dash = false;
            for ch in inner.chars() {
                if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                    out.push(ch);
                    last_dash = false;
                } else if !last_dash {
                    out.push('-');
                    last_dash = true;
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    let local = email
        .split('@')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if local.is_empty() {
        "account".to_string()
    } else {
        local
    }
}

fn parse_expiry_ms(tok: &serde_json::Value) -> u64 {
    if let Some(exp) = tok.get("expiry") {
        if let Some(s) = exp.as_str()
            && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
        {
            return dt.timestamp_millis().max(0) as u64;
        }
        if let Some(n) = exp.as_u64() {
            return n;
        }
        if let Some(n) = exp.as_f64()
            && n.is_finite()
            && n >= 0.0
        {
            return n as u64;
        }
    }
    let expires_in = tok
        .get("expires_in")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(3600.0);
    unix_millis_now().saturating_add((expires_in * 1000.0) as u64)
}

#[derive(Deserialize)]
struct AgOauthTokenFile {
    id_token_email: Option<String>,
    token: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct AcpTokenFile {
    project_id: Option<String>,
}

pub fn discover_t3_antigravity_accounts(t3_dir: &Path) -> Vec<AntigravityAccountOption> {
    let ag_dir = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let Ok(entries) = fs::read_dir(&ag_dir) else {
        return Vec::new();
    };
    let cache_by_hash = load_t3_antigravity_cache_meta(t3_dir);
    let mut accounts = Vec::new();

    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let hash = entry.file_name().to_string_lossy().into_owned();
        let token_path = entry
            .path()
            .join("antigravity-acp")
            .join("antigravity-oauth-token");
        let Ok(content) = fs::read_to_string(&token_path) else {
            continue;
        };
        let Ok(raw) = serde_json::from_str::<AgOauthTokenFile>(&content) else {
            continue;
        };
        let email = raw
            .id_token_email
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if email.is_empty() {
            continue;
        }

        let tok_val = raw.token.unwrap_or(serde_json::Value::Null);
        let access_token = tok_val
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let refresh_token = tok_val
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut project_id = "aicode-consumers".to_string();
        let acp_token_path = entry.path().join("antigravity-acp").join("acp_token.json");
        if let Ok(acp_raw) = fs::read_to_string(acp_token_path)
            && let Ok(acp) = serde_json::from_str::<AcpTokenFile>(&acp_raw)
            && let Some(pid) = acp
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            project_id = pid.to_string();
        }

        let expires_at = parse_expiry_ms(&tok_val);
        let cache_meta = cache_by_hash.get(&hash);
        let label = cache_meta
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|| email.clone());
        let alias = derive_alias(cache_meta.map(|m| m.display_name.as_str()), &email);
        let instance_id = cache_meta
            .map(|m| m.instance_id.clone())
            .unwrap_or_else(|| hash.clone());

        accounts.push(AntigravityAccountOption {
            value: format!("t3:{hash}"),
            mode: AccountMode::T3,
            name: label.clone(),
            description: format!("{email} · T3 Code"),
            alias,
            label,
            email,
            hash,
            instance_id,
            token_path,
            expires_at,
            project_id,
            access_token,
            refresh_token,
        });
    }

    accounts.sort_by(|a, b| natural_cmp(&a.instance_id, &b.instance_id));
    accounts
}

struct NativeTokenInfo {
    email: String,
    token_path: PathBuf,
    access_token: String,
    refresh_token: String,
    expires_at: u64,
    project_id: String,
    from_standalone_agy: bool,
}

#[derive(Deserialize)]
struct JcodeNativeOauthFile {
    email: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_at: Option<u64>,
    project_id: Option<String>,
}

fn read_native_antigravity_token_info(
    home_dir: &Path,
    jcode_dir: &Path,
) -> Option<NativeTokenInfo> {
    let standalone_path = home_dir
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    if let Ok(content) = fs::read_to_string(&standalone_path)
        && let Ok(raw) = serde_json::from_str::<AgOauthTokenFile>(&content)
    {
        let email = raw
            .id_token_email
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if !email.is_empty() {
            let tok = raw.token.unwrap_or(serde_json::Value::Null);
            return Some(NativeTokenInfo {
                email,
                token_path: standalone_path,
                access_token: tok
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                refresh_token: tok
                    .get("refresh_token")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                expires_at: parse_expiry_ms(&tok),
                project_id: "aicode-consumers".to_string(),
                from_standalone_agy: true,
            });
        }
    }

    let jcode_oauth_path = jcode_dir.join("antigravity_oauth.json");
    if let Ok(content) = fs::read_to_string(&jcode_oauth_path)
        && let Ok(raw) = serde_json::from_str::<JcodeNativeOauthFile>(&content)
    {
        let email = raw
            .email
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if !email.is_empty() {
            return Some(NativeTokenInfo {
                email,
                token_path: jcode_oauth_path,
                access_token: raw.access_token.unwrap_or_default(),
                refresh_token: raw.refresh_token.unwrap_or_default(),
                expires_at: raw
                    .expires_at
                    .unwrap_or_else(|| unix_millis_now().saturating_add(3600 * 1000)),
                project_id: raw
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("aicode-consumers")
                    .to_string(),
                from_standalone_agy: false,
            });
        }
    }

    None
}

pub fn discover_native_jcode_antigravity_account(
    home_dir: &Path,
    jcode_dir: &Path,
    t3_accounts: &[AntigravityAccountOption],
    include_placeholder: bool,
) -> Option<AntigravityAccountOption> {
    if let Some(info) = read_native_antigravity_token_info(home_dir, jcode_dir) {
        let matches_t3 = t3_accounts
            .iter()
            .any(|acc| !acc.email.is_empty() && acc.email.eq_ignore_ascii_case(&info.email));
        if !include_placeholder && !info.from_standalone_agy && matches_t3 {
            return None;
        }
        let short_email = info
            .email
            .split('@')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&info.email);
        let label = format!("J-Code Native ({short_email})");
        return Some(AntigravityAccountOption {
            value: "jcode".to_string(),
            mode: AccountMode::Jcode,
            name: label.clone(),
            description: format!("{} · J-Code / agy", info.email),
            alias: "jcode".to_string(),
            label,
            email: info.email,
            hash: String::new(),
            instance_id: "jcode-native".to_string(),
            token_path: info.token_path,
            expires_at: info.expires_at,
            project_id: info.project_id,
            access_token: info.access_token,
            refresh_token: info.refresh_token,
        });
    }

    if !include_placeholder {
        return None;
    }

    Some(AntigravityAccountOption {
        value: "jcode".to_string(),
        mode: AccountMode::Jcode,
        name: "J-Code Native".to_string(),
        description: "Use J-Code / standalone agy login".to_string(),
        alias: "jcode".to_string(),
        label: "J-Code Native".to_string(),
        email: String::new(),
        hash: String::new(),
        instance_id: "jcode-native".to_string(),
        token_path: home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token"),
        expires_at: 0,
        project_id: "aicode-consumers".to_string(),
        access_token: String::new(),
        refresh_token: String::new(),
    })
}

pub fn list_selectable_antigravity_accounts(
    source: AccountSource,
    paths: &AppPaths,
) -> Vec<AntigravityAccountOption> {
    if source == AccountSource::Jcode {
        return discover_native_jcode_antigravity_account(
            &paths.home_dir,
            &paths.jcode_dir,
            &[],
            true,
        )
        .into_iter()
        .collect();
    }

    let mut t3_accounts = discover_t3_antigravity_accounts(&paths.t3_dir);
    if source == AccountSource::T3 {
        return t3_accounts;
    }

    let include_placeholder = t3_accounts.is_empty();
    if let Some(native) = discover_native_jcode_antigravity_account(
        &paths.home_dir,
        &paths.jcode_dir,
        &t3_accounts,
        include_placeholder,
    ) {
        t3_accounts.push(native);
    }
    t3_accounts
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAccountState {
    mode: Option<String>,
    hash: Option<String>,
    alias: Option<String>,
    email: Option<String>,
    updated_at: Option<u64>,
}

pub fn read_account_state_file(file_path: &Path) -> Option<ActiveAccountState> {
    let content = fs::read_to_string(file_path).ok()?;
    let raw: RawAccountState = serde_json::from_str(&content).ok()?;
    let mode = if raw.mode.as_deref() == Some("jcode") {
        "jcode".to_string()
    } else {
        "t3".to_string()
    };
    let hash = raw.hash.as_deref().map(str::trim).unwrap_or("").to_string();
    let email = raw
        .email
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let alias_raw = raw
        .alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if mode == "t3" && hash.is_empty() && email.is_empty() {
        return None;
    }
    let alias = alias_raw.unwrap_or_else(|| {
        if !email.is_empty() {
            email
                .split('@')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string()
        } else {
            mode.clone()
        }
    });
    Some(ActiveAccountState {
        mode,
        hash,
        alias,
        email,
        updated_at: raw.updated_at,
    })
}

pub fn write_account_state_file(
    file_path: &Path,
    state: &ActiveAccountState,
) -> std::io::Result<()> {
    let payload = ActiveAccountState {
        mode: state.mode.clone(),
        hash: state.hash.clone(),
        alias: if state.alias.is_empty() {
            if state.is_jcode() {
                "jcode".to_string()
            } else {
                "unknown".to_string()
            }
        } else {
            state.alias.clone()
        },
        email: state.email.clone(),
        updated_at: Some(state.updated_at.unwrap_or_else(unix_millis_now)),
    };
    atomic_write_json_pretty(file_path, &payload)
}

pub fn find_t3_profile_dir_by_hash(hash: &str, t3_dir: &Path) -> Option<PathBuf> {
    let trimmed = hash.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dir = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(trimmed);
    let tok_path = dir.join("antigravity-acp").join("antigravity-oauth-token");
    if tok_path.exists() { Some(dir) } else { None }
}

pub fn find_t3_hash_by_email(email: &str, t3_dir: &Path) -> Option<String> {
    let target = email.trim().to_ascii_lowercase();
    if target.is_empty() {
        return None;
    }
    let ag_dir = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let entries = fs::read_dir(&ag_dir).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let tok_path = entry
            .path()
            .join("antigravity-acp")
            .join("antigravity-oauth-token");
        if let Ok(content) = fs::read_to_string(&tok_path)
            && let Ok(raw) = serde_json::from_str::<AgOauthTokenFile>(&content)
            && let Some(found_email) = raw.id_token_email.as_deref().map(str::trim)
            && found_email.eq_ignore_ascii_case(&target)
        {
            return Some(entry.file_name().to_string_lossy().into_owned());
        }
    }
    None
}

pub fn resolve_active_antigravity_account(
    source: AccountSource,
    instance_state_path: Option<&Path>,
    paths: &AppPaths,
) -> ActiveAccountState {
    let options = list_selectable_antigravity_accounts(source, paths);

    // 1. Explicit env override
    if let Some(env_hash) =
        env_with_fallback("T3CODE_JCODE_AG_PROFILE_HASH", "JCODE_AG_PROFILE_HASH")
        && source != AccountSource::Jcode
    {
        if let Some(matched) = options
            .iter()
            .find(|o| o.mode == AccountMode::T3 && o.hash == env_hash)
        {
            return ActiveAccountState {
                mode: "t3".to_string(),
                hash: matched.hash.clone(),
                alias: matched.alias.clone(),
                email: matched.email.clone(),
                updated_at: None,
            };
        }
        if find_t3_profile_dir_by_hash(&env_hash, &paths.t3_dir).is_some() {
            let short = env_hash.chars().take(8).collect();
            return ActiveAccountState {
                mode: "t3".to_string(),
                hash: env_hash,
                alias: short,
                email: String::new(),
                updated_at: None,
            };
        }
    }

    // 2. Per-thread state file
    if let Some(inst_path) = instance_state_path
        && let Some(inst) = read_account_state_file(inst_path)
    {
        if inst.is_jcode() && source != AccountSource::T3 {
            return inst;
        }
        if !inst.is_jcode() && source != AccountSource::Jcode {
            return inst;
        }
    }

    // 3. Forced jcode mode
    if source == AccountSource::Jcode {
        let native = options.iter().find(|o| o.mode == AccountMode::Jcode);
        return ActiveAccountState {
            mode: "jcode".to_string(),
            hash: String::new(),
            alias: native
                .map(|n| n.alias.clone())
                .unwrap_or_else(|| "jcode".to_string()),
            email: native.map(|n| n.email.clone()).unwrap_or_default(),
            updated_at: None,
        };
    }

    // 4. Global ag-active.json
    if let Some(active_global) = read_account_state_file(&paths.jcode_dir.join("ag-active.json")) {
        if active_global.is_jcode() && source != AccountSource::T3 {
            return active_global;
        }
        if !active_global.is_jcode() {
            if let Some(matched) = options.iter().find(|o| {
                o.mode == AccountMode::T3
                    && ((!active_global.hash.is_empty() && o.hash == active_global.hash)
                        || (!active_global.email.is_empty()
                            && o.email.eq_ignore_ascii_case(&active_global.email)))
            }) {
                return ActiveAccountState {
                    mode: "t3".to_string(),
                    hash: matched.hash.clone(),
                    alias: matched.alias.clone(),
                    email: matched.email.clone(),
                    updated_at: None,
                };
            }
            return active_global;
        }
    }

    // 5. Fallback to ~/.jcode/antigravity_oauth.json matching T3 account
    if let Ok(content) = fs::read_to_string(paths.jcode_dir.join("antigravity_oauth.json"))
        && let Ok(parsed) = serde_json::from_str::<JcodeNativeOauthFile>(&content)
        && let Some(email) = parsed
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Some(matched) = options
            .iter()
            .find(|o| !o.email.is_empty() && o.email.eq_ignore_ascii_case(email))
    {
        return ActiveAccountState {
            mode: matched.mode.as_str().to_string(),
            hash: matched.hash.clone(),
            alias: matched.alias.clone(),
            email: matched.email.clone(),
            updated_at: None,
        };
    }

    // 6. First available option
    if let Some(first) = options.first() {
        return ActiveAccountState {
            mode: first.mode.as_str().to_string(),
            hash: first.hash.clone(),
            alias: first.alias.clone(),
            email: first.email.clone(),
            updated_at: None,
        };
    }

    ActiveAccountState {
        mode: "t3".to_string(),
        hash: String::new(),
        alias: "none".to_string(),
        email: String::new(),
        updated_at: None,
    }
}

pub fn find_account_choice_value(
    active: Option<&ActiveAccountState>,
    options: &[AntigravityAccountOption],
) -> String {
    if options.is_empty() {
        return String::new();
    }
    if let Some(act) = active {
        if act.is_jcode()
            && let Some(m) = options.iter().find(|o| o.mode == AccountMode::Jcode)
        {
            return m.value.clone();
        }
        if !act.hash.is_empty()
            && let Some(m) = options
                .iter()
                .find(|o| o.mode == AccountMode::T3 && o.hash == act.hash)
        {
            return m.value.clone();
        }
        if !act.email.is_empty()
            && let Some(m) = options
                .iter()
                .find(|o| !o.email.is_empty() && o.email.eq_ignore_ascii_case(&act.email))
        {
            return m.value.clone();
        }
    }
    options[0].value.clone()
}
