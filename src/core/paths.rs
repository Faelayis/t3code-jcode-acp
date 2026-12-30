//! Host paths, `T3CODE_HOME` / `JCODE_HOME` resolution, T3-visible command probing,
//! managed Antigravity runtime lookup, and Antigravity environment sanitization.
//!
//! Key invariants:
//! - `T3CODE_HOME` takes precedence over legacy `T3_HOME`, with `~/` home expansion.
//! - Windows `PATH` lookups follow `PATHEXT` strictly so extensionless POSIX shims never shadow `.cmd`/`.exe`.
//! - `resolve_t3_visible_command_on_path` excludes Cargo-only directories unless already on `PATH`,
//!   matching T3 Code's executable validation.

// Ref: refs/t3code/main/apps/server/src/cli/config.ts (T3CODE_HOME)
// Ref: refs/t3code/main/apps/server/src/os-jank.ts (resolveBaseDir, expandHomePath)
// Ref: refs/t3code/main/packages/shared/src/shell.ts (resolveSpawnExecutableWithNode, resolveWindowsPathExtensions)
// Ref: refs/t3code/main/apps/server/src/provider/AntigravityInstallation.ts (managed runtime active.json/.install-complete.json)
// Ref: refs/t3code/main/apps/server/src/provider/antigravityAuthSupport.ts (removedEnvironmentKeys, resolveAntigravityCaBundle)
// Ref: refs/jcode/master/crates/jcode-storage/src/lib.rs (jcode_dir)

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Synthetic `SSH_CONNECTION` fallback passed to spawned `agy` child processes when unset,
/// matching T3 Code's Antigravity runtime environment so CLI auth and headless stdio behave cleanly.
pub const ANTIGRAVITY_SSH_CONNECTION_FALLBACK: &str = "127.0.0.1 0 127.0.0.1 0";

// Ref: refs/t3code/main/apps/server/src/provider/antigravityAuthSupport.ts (removedEnvironmentKeys)
/// Environment variable names stripped before spawning `agy` so ambient API keys, cloud project
/// overrides, Electron flags, or conflicting `GEMINI_HOME` settings cannot override profile isolation.
pub const REMOVED_ANTIGRAVITY_ENV_KEYS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GCLOUD_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT",
    "AGY_ACP_ENABLE_OAUTH",
    "GEMINI_HOME",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
    "BROWSER",
    "PYTHONUNBUFFERED",
    "ELECTRON_RUN_AS_NODE",
    "CHROME_CRASHPAD_PIPE_NAME",
];

/// Well-known system CA bundle locations probed on Linux when setting `SSL_CERT_FILE` for `agy`.
const ANTIGRAVITY_LINUX_CA_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-bundle.crt",
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
];

// Ref: refs/t3code/main/apps/server/src/os-jank.ts (expandHomePath)
/// Trims `raw` and expands leading `"~"`, `"~/"`, or `"~\\"` prefixes against `home_dir`.
///
/// Paths that do not begin with a tilde segment are returned verbatim after whitespace trimming.
pub fn expand_home_path(raw: &str, home_dir: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir.to_path_buf();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return if rest.is_empty() {
            home_dir.to_path_buf()
        } else {
            home_dir.join(rest)
        };
    }
    PathBuf::from(trimmed)
}

/// Deserialized `<t3_dir>/tools/antigravity-acp/<platform>-<arch>/active.json` pointer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3ActiveRelease {
    /// Active managed release directory name under `versions/`.
    release_id: Option<String>,
}

/// Nested `executable` metadata inside a managed Antigravity release's `.install-complete.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3InstalledExecutable {
    /// Executable filename relative to the release directory (e.g. `agy.exe` or `antigravity`).
    name: Option<String>,
}

/// Deserialized `.install-complete.json` marker confirming a managed `agy` install finished.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3InstalledRelease {
    /// Optional executable descriptor overriding the OS default binary name.
    executable: Option<T3InstalledExecutable>,
}

// Ref: refs/t3code/main/apps/server/src/provider/AntigravityInstallation.ts (managedDirectory, resolveManagedUnlocked)
/// Resolves T3 Code's self-managed Antigravity binary under `<t3_dir>/tools/antigravity-acp/`.
///
/// Reads `active.json` to find `releaseId`, verifies `<releaseId>/.install-complete.json` exists
/// and parses cleanly, and checks that the declared (or platform-default `agy.exe` / `antigravity`)
/// binary file exists on disk. Returns `None` if no complete managed installation is found.
pub fn resolve_t3_managed_agy_bin(t3_dir: &Path) -> Option<PathBuf> {
    // Map Rust target OS/arch labels onto T3 Code's Node-style `<platform>-<arch>` directory names.
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        "linux" => "linux",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let managed_dir = t3_dir
        .join("tools")
        .join("antigravity-acp")
        .join(format!("{platform}-{arch}"));
    // `active.json` selects the current release ID; only proceed if `.install-complete.json`
    // confirms that release directory finished extracting.
    let active_str = fs::read_to_string(managed_dir.join("active.json")).ok()?;
    let active: T3ActiveRelease = serde_json::from_str(&active_str).ok()?;
    let release_id = active
        .release_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let version_dir = managed_dir.join("versions").join(release_id);
    let record_str = fs::read_to_string(version_dir.join(".install-complete.json")).ok()?;
    let record: T3InstalledRelease = serde_json::from_str(&record_str).ok()?;
    let default_exe = if platform == "win32" {
        "agy.exe"
    } else {
        "antigravity"
    };
    let exe_name = record
        .executable
        .and_then(|e| e.name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_exe.to_string());
    let candidate = version_dir.join(exe_name);
    candidate.is_file().then_some(candidate)
}

// Ref: refs/t3code/main/apps/server/src/provider/antigravityAuthSupport.ts (resolveAntigravityCaBundle)
/// Probes for an existing system CA bundle path on Linux when neither `SSL_CERT_FILE` nor
/// `SSL_CERT_DIR` is already set in the environment.
///
/// Checks `NIX_SSL_CERT_FILE` first, followed by standard distro bundle paths in
/// `ANTIGRAVITY_LINUX_CA_BUNDLES`, returning `None` on non-Linux hosts or when TLS env vars are set.
pub fn resolve_antigravity_ca_bundle() -> Option<String> {
    if std::env::consts::OS != "linux" {
        return None;
    }
    if non_empty_env("SSL_CERT_FILE").is_some() || non_empty_env("SSL_CERT_DIR").is_some() {
        return None;
    }
    let nix_ca = non_empty_env("NIX_SSL_CERT_FILE");
    nix_ca
        .into_iter()
        .chain(
            ANTIGRAVITY_LINUX_CA_BUNDLES
                .iter()
                .map(|s| (*s).to_string()),
        )
        .find(|candidate| {
            let p = Path::new(candidate);
            p.is_absolute() && p.exists()
        })
}

/// Removes Antigravity-conflicting env vars (such as `GEMINI_API_KEY` or `GOOGLE_CLOUD_PROJECT`)
/// from a synchronous `Command` so `agy` authenticates strictly with its isolated `--gemini-dir` profile.
pub fn apply_scrubbed_antigravity_env_std(cmd: &mut std::process::Command) {
    let removed: HashSet<&str> = REMOVED_ANTIGRAVITY_ENV_KEYS.iter().copied().collect();
    for (k, _) in env::vars() {
        if removed.contains(k.to_ascii_uppercase().as_str()) {
            cmd.env_remove(&k);
        }
    }
    for k in REMOVED_ANTIGRAVITY_ENV_KEYS {
        cmd.env_remove(k);
    }
}

/// Async `tokio::process::Command` counterpart of `apply_scrubbed_antigravity_env_std`.
///
/// Scrubs every key in `REMOVED_ANTIGRAVITY_ENV_KEYS` (performing a case-insensitive sweep over
/// inherited process environment keys as well) before launching `agy` asynchronously.
pub fn apply_scrubbed_antigravity_env_tokio(cmd: &mut tokio::process::Command) {
    let removed: HashSet<&str> = REMOVED_ANTIGRAVITY_ENV_KEYS.iter().copied().collect();
    for (k, _) in env::vars() {
        if removed.contains(k.to_ascii_uppercase().as_str()) {
            cmd.env_remove(&k);
        }
    }
    for k in REMOVED_ANTIGRAVITY_ENV_KEYS {
        cmd.env_remove(k);
    }
}

/// Resolved workspace and runtime directories for T3 Code, J-Code, and Antigravity.
#[derive(Debug, Clone)]
pub struct AppPaths {
    /// Resolved user home directory (`USERPROFILE` / `HOME`).
    pub home_dir: PathBuf,
    /// Windows `LOCALAPPDATA` directory or `<home_dir>/AppData/Local` fallback.
    pub local_appdata: PathBuf,
    /// Windows `APPDATA` directory or `<home_dir>/AppData/Roaming` fallback.
    pub appdata: PathBuf,
    /// T3 Code root state directory (`T3CODE_HOME`, `T3_HOME`, or `<home_dir>/.t3`).
    pub t3_dir: PathBuf,
    /// J-Code state directory (`JCODE_HOME` or `<home_dir>/.jcode`).
    pub jcode_dir: PathBuf,
    /// Resolved `jcode` executable path or bare command name (`JCODE_BIN` override or standard locations).
    pub jcode_bin: String,
    /// Resolved Antigravity `agy` executable path or command name (`AGY_BIN`, `PATH`, user bins, or managed runtime).
    pub agy_bin: String,
    /// Destination path for the installed `agy-shim` multi-call binary inside `<jcode_dir>/bin/`.
    pub agy_shim_path: PathBuf,
}

impl AppPaths {
    /// Discovers host paths and tool binaries from the current process environment.
    ///
    /// Applies T3 Code (`T3CODE_HOME` -> `T3_HOME` -> `~/.t3`) and J-Code (`JCODE_HOME` -> `~/.jcode`)
    /// precedence with tilde expansion, then probes `JCODE_BIN` and `AGY_BIN` -> `PATH` -> user bin
    /// directories -> T3 Code's managed `antigravity-acp` release.
    pub fn from_env() -> Self {
        let home_dir = resolve_home_dir();
        let local_appdata = non_empty_env("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join("AppData").join("Local"));
        let appdata = non_empty_env("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join("AppData").join("Roaming"));
        // Ref: refs/t3code/main/apps/server/src/cli/config.ts (T3CODE_HOME), os-jank.ts (resolveBaseDir)
        let t3_dir = env_with_fallback("T3CODE_HOME", "T3_HOME")
            .map(|raw| expand_home_path(&raw, &home_dir))
            .unwrap_or_else(|| home_dir.join(".t3"));
        // Ref: refs/jcode/master/crates/jcode-storage/src/lib.rs (jcode_dir)
        let jcode_dir = non_empty_env("JCODE_HOME")
            .map(|raw| expand_home_path(&raw, &home_dir))
            .unwrap_or_else(|| home_dir.join(".jcode"));

        let jcode_bin = non_empty_env("JCODE_BIN").unwrap_or_else(|| {
            resolve_default_bin(
                &local_appdata.join("jcode").join("bin").join("jcode.exe"),
                &[
                    home_dir.join(".local").join("bin").join("jcode"),
                    PathBuf::from("/usr/local/bin/jcode"),
                    PathBuf::from("jcode"),
                ],
            )
        });

        // Ref: refs/t3code/main/apps/server/src/provider/AntigravityInstallation.ts (resolve: override -> PATH -> managed)
        let search_env = CommandSearchEnv::from_process();
        let agy_bin = non_empty_env("AGY_BIN").unwrap_or_else(|| {
            if let Some(found) = resolve_command_on_path("agy", &search_env, cfg!(windows)) {
                return found.to_string_lossy().into_owned();
            }
            let win_default = local_appdata.join("agy").join("bin").join("agy.exe");
            if cfg!(windows) && win_default.is_file() {
                return win_default.to_string_lossy().into_owned();
            }
            if !cfg!(windows) {
                for cand in [
                    home_dir.join(".local").join("bin").join("agy"),
                    PathBuf::from("/usr/local/bin/agy"),
                ] {
                    if cand.is_file() {
                        return cand.to_string_lossy().into_owned();
                    }
                }
            }
            if let Some(managed) = resolve_t3_managed_agy_bin(&t3_dir) {
                return managed.to_string_lossy().into_owned();
            }
            "agy".to_string()
        });

        let shim_name = if cfg!(windows) {
            "agy-shim.exe"
        } else {
            "agy-shim"
        };
        let agy_shim_path = jcode_dir.join("bin").join(shim_name);

        Self {
            home_dir,
            local_appdata,
            appdata,
            t3_dir,
            jcode_dir,
            jcode_bin,
            agy_bin,
            agy_shim_path,
        }
    }
}

/// Reads environment variable `key` and returns `Some(trimmed)` only when non-empty.
pub fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().and_then(|v| {
        let trimmed = v.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    })
}

/// Reads `primary` from the environment, falling back to `legacy` if `primary` is unset or blank.
///
/// Used throughout the crate to support `T3CODE_JCODE_*` and `T3CODE_HOME` variables while
/// remaining compatible with older `JCODE_*` and `T3_HOME` names.
pub fn env_with_fallback(primary: &str, legacy: &str) -> Option<String> {
    non_empty_env(primary).or_else(|| non_empty_env(legacy))
}

// Ref: refs/t3code/main/apps/server/src/provider/Drivers/AntigravitySkills.ts (resolveUserHomeDirectory)
/// Resolves the current user's home directory across Windows and POSIX hosts.
///
/// On Windows, checks `USERPROFILE`, `HOME`, and `HOMEDRIVE` + `HOMEPATH`; on Unix, checks
/// `HOME` then `USERPROFILE`. Falls back to `"."` when none are set.
pub fn resolve_home_dir() -> PathBuf {
    if cfg!(windows) {
        non_empty_env("USERPROFILE")
            .or_else(|| non_empty_env("HOME"))
            .or_else(|| {
                let drive = non_empty_env("HOMEDRIVE")?;
                let path = non_empty_env("HOMEPATH")?;
                Some(format!("{drive}{path}"))
            })
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        non_empty_env("HOME")
            .or_else(|| non_empty_env("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// Picks an existing binary path from platform defaults or falls back to a bare command stem.
///
/// On Windows, returns `win_path` if present on disk, otherwise its file stem (e.g. `"jcode"`).
/// On Unix, returns the first existing absolute/relative candidate containing `'/'`, or the final
/// entry in `unix_candidates`.
pub fn resolve_default_bin(win_path: &Path, unix_candidates: &[PathBuf]) -> String {
    if cfg!(windows) {
        if win_path.exists() {
            return win_path.to_string_lossy().into_owned();
        }
        return win_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    for candidate in unix_candidates {
        let s = candidate.to_string_lossy();
        if s.contains('/') && candidate.exists() {
            return s.into_owned();
        }
    }
    unix_candidates
        .last()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Returns `true` when `is_windows` is set and `file_path` ends with `.cmd` or `.bat` (case-insensitive).
///
/// T3 Code rejects Windows batch shims for local ACP providers because batch wrappers alter
/// quoting, stdio piping, and exit codes.
pub fn is_windows_batch_shim(file_path: &str, is_windows: bool) -> bool {
    if !is_windows {
        return false;
    }
    let lower = file_path.trim().to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

// Ref: refs/t3code/main/packages/shared/src/shell.ts (resolveWindowsPathExtensions)
/// Parses Windows `PATHEXT` into deduplicated uppercase extensions with leading dots.
///
/// Empty segments are ignored and missing dots are prepended; if `pathext` is `None` or yields
/// no extensions, defaults to `[".COM", ".EXE", ".BAT", ".CMD"]`.
pub fn resolve_windows_path_extensions(pathext: Option<&str>) -> Vec<String> {
    let mut parsed = Vec::new();
    let mut seen = HashSet::new();
    if let Some(raw) = pathext {
        for entry in raw.split(';') {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = if trimmed.starts_with('.') {
                trimmed.to_ascii_uppercase()
            } else {
                format!(".{}", trimmed.to_ascii_uppercase())
            };
            if seen.insert(normalized.clone()) {
                parsed.push(normalized);
            }
        }
    }
    if parsed.is_empty() {
        vec![
            ".COM".to_string(),
            ".EXE".to_string(),
            ".BAT".to_string(),
            ".CMD".to_string(),
        ]
    } else {
        parsed
    }
}

/// Checks whether `candidate` is an existing regular file runnable on the target platform.
///
/// On Windows, requires a file extension present in `windows_exts` (typically from `PATHEXT`).
/// On Unix, requires at least one executable permission bit (`0o111`).
fn is_executable_file(candidate: &Path, is_windows: bool, windows_exts: &[String]) -> bool {
    let Ok(meta) = fs::metadata(candidate) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        let Some(ext) = candidate.extension().and_then(|s| s.to_str()) else {
            return false;
        };
        let norm = format!(".{}", ext.to_ascii_uppercase());
        return windows_exts.contains(&norm);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Search environment snapshot passed to `PATH` / `PATHEXT` executable resolution for testability.
#[derive(Debug, Clone, Default)]
pub struct CommandSearchEnv {
    /// Raw `PATH` variable (`;` separated on Windows, `:` separated on POSIX).
    pub path_env: String,
    /// Optional raw `PATHEXT` variable used for Windows executable extension matching.
    pub pathext: Option<String>,
    /// User home directory (`USERPROFILE` or `HOME`) for probing `~/.local/bin`, `~/.cargo/bin`, etc.
    pub home_dir: Option<String>,
    /// `BUN_INSTALL` override whose `bin/` folder is searched when `include_cargo_dirs` is `true`.
    pub bun_install: Option<String>,
    /// `CARGO_HOME` override whose `bin/` folder is searched when `include_cargo_dirs` is `true`.
    pub cargo_home: Option<String>,
    /// Windows `APPDATA` directory used to check `%APPDATA%/npm`.
    pub appdata: Option<String>,
    /// Windows `LOCALAPPDATA` directory used to check `Programs/nodejs`, `Volta/bin`, and `pnpm`.
    pub local_appdata: Option<String>,
}

impl CommandSearchEnv {
    /// Captures `PATH`, `PATHEXT` (case-insensitively on Windows), and package-manager home vars
    /// from the live process environment.
    pub fn from_process() -> Self {
        let path_env = env::vars()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| v)
            .unwrap_or_default();
        let pathext = env::vars()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATHEXT"))
            .map(|(_, v)| v)
            .filter(|v| !v.trim().is_empty());
        Self {
            path_env,
            pathext,
            home_dir: non_empty_env("USERPROFILE").or_else(|| non_empty_env("HOME")),
            bun_install: non_empty_env("BUN_INSTALL"),
            cargo_home: non_empty_env("CARGO_HOME"),
            appdata: non_empty_env("APPDATA"),
            local_appdata: non_empty_env("LOCALAPPDATA"),
        }
    }
}

/// Searches `search_env.path_env` followed by platform-standard CLI directories for `command_name`.
///
/// When `include_cargo_dirs` is `false`, `CARGO_HOME/bin`, `BUN_INSTALL/bin`, `~/.cargo/bin`, and
/// `~/.bun/bin` are omitted unless already present on `PATH`, matching T3 Code's executable lookup.
/// On Windows, directory deduplication is case-insensitive and `candidate_names` strictly follow
/// `PATHEXT` so extensionless POSIX shims never shadow `.exe`/`.cmd` binaries.
fn resolve_command_in_dirs(
    command_name: &str,
    search_env: &CommandSearchEnv,
    is_windows: bool,
    include_cargo_dirs: bool,
) -> Option<PathBuf> {
    let trimmed = command_name.trim();
    if trimmed.is_empty() {
        return None;
    }

    let separator = if is_windows { ';' } else { ':' };
    let path_dirs: Vec<PathBuf> = search_env
        .path_env
        .split(separator)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();

    let mut extra_dirs = Vec::new();
    // Only append Cargo/Bun bin directories outside `PATH` when called for local diagnostics;
    // T3-visible resolution excludes them unless the user added them to `PATH`.
    if include_cargo_dirs {
        if let Some(cargo) = &search_env.cargo_home {
            extra_dirs.push(PathBuf::from(cargo).join("bin"));
        }
        if let Some(bun) = &search_env.bun_install {
            extra_dirs.push(PathBuf::from(bun).join("bin"));
        }
        if let Some(home) = &search_env.home_dir {
            let h = PathBuf::from(home);
            extra_dirs.push(h.join(".cargo").join("bin"));
            extra_dirs.push(h.join(".bun").join("bin"));
        }
    }
    // Ref: refs/t3code/main/packages/shared/src/shell.ts (resolveKnownWindowsCliDirs, listExistingPosixCliDirs)
    if is_windows {
        if let Some(appdata) = &search_env.appdata {
            extra_dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(local) = &search_env.local_appdata {
            let l = PathBuf::from(local);
            extra_dirs.push(l.join("Programs").join("nodejs"));
            extra_dirs.push(l.join("Volta").join("bin"));
            extra_dirs.push(l.join("pnpm"));
        }
        if let Some(home) = &search_env.home_dir {
            let h = PathBuf::from(home);
            extra_dirs.push(h.join(".local").join("bin"));
            extra_dirs.push(h.join(".bun").join("bin"));
            extra_dirs.push(h.join("scoop").join("shims"));
        }
    } else {
        extra_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        extra_dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
        extra_dirs.push(PathBuf::from("/usr/local/bin"));
        if let Some(home) = &search_env.home_dir {
            extra_dirs.push(PathBuf::from(home).join(".local").join("bin"));
        }
    }

    let mut seen = HashSet::new();
    let mut ordered_dirs = Vec::new();
    for dir in path_dirs.into_iter().chain(extra_dirs) {
        let s = dir.to_string_lossy();
        let key = if is_windows {
            s.to_ascii_lowercase()
        } else {
            s.into_owned()
        };
        if seen.insert(key) {
            ordered_dirs.push(dir);
        }
    }

    let windows_exts = if is_windows {
        resolve_windows_path_extensions(search_env.pathext.as_deref())
    } else {
        Vec::new()
    };

    // Build candidate filenames in priority order: on Windows, enforce PATHEXT extensions
    // (preserving explicit extension if valid, otherwise expanding `.ext` across PATHEXT).
    let candidate_names: Vec<String> = if is_windows {
        let explicit_ext = Path::new(trimmed)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| format!(".{}", s.to_ascii_uppercase()));
        let mut names = Vec::new();
        let mut seen_names = HashSet::new();
        if let Some(ref norm_ext) = explicit_ext
            && windows_exts.contains(norm_ext)
        {
            let stem = &trimmed[..trimmed.len() - norm_ext.len()];
            for cand in [
                trimmed.to_string(),
                format!("{stem}{norm_ext}"),
                format!("{stem}{}", norm_ext.to_ascii_lowercase()),
            ] {
                if seen_names.insert(cand.clone()) {
                    names.push(cand);
                }
            }
        } else {
            // Never probe extensionless files on Windows so POSIX shims cannot hide `.cmd`/`.bat`.
            for ext in &windows_exts {
                for cand in [
                    format!("{trimmed}{}", ext.to_ascii_lowercase()),
                    format!("{trimmed}{ext}"),
                ] {
                    if seen_names.insert(cand.clone()) {
                        names.push(cand);
                    }
                }
            }
        }
        names
    } else {
        vec![trimmed.to_string()]
    };

    for dir in ordered_dirs {
        for cand_name in &candidate_names {
            let candidate = dir.join(cand_name);
            if is_executable_file(&candidate, is_windows, &windows_exts) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves a CLI command on `PATH` plus well-known package manager and Cargo/Bun bin directories.
pub fn resolve_command_on_path(
    command_name: &str,
    search_env: &CommandSearchEnv,
    is_windows: bool,
) -> Option<PathBuf> {
    resolve_command_in_dirs(command_name, search_env, is_windows, true)
}

// Ref: refs/t3code/main/packages/shared/src/shell.ts (resolveKnownWindowsCliDirs, listExistingPosixCliDirs)
/// Resolves a CLI command across dirs that T3 Code searches natively, excluding Cargo/Bun-only
/// directories unless they already appear on `PATH`.
pub fn resolve_t3_visible_command_on_path(
    command_name: &str,
    search_env: &CommandSearchEnv,
    is_windows: bool,
) -> Option<PathBuf> {
    resolve_command_in_dirs(command_name, search_env, is_windows, false)
}

/// Returns `true` if `bin` resolves to an existing regular file (when given as an explicit or
/// relative path containing separators) or to an executable found via `resolve_command_on_path`.
pub fn command_exists_or_on_path(
    bin: &str,
    search_env: &CommandSearchEnv,
    is_windows: bool,
) -> bool {
    let trimmed = bin.trim();
    if trimmed.is_empty() {
        return false;
    }
    let p = Path::new(trimmed);
    if p.components().count() > 1 || p.is_absolute() {
        p.is_file()
    } else {
        resolve_command_on_path(trimmed, search_env, is_windows).is_some()
    }
}

/// Atomically writes `bytes` to `path` via a synced sibling temporary file and atomic rename.
///
/// Creates missing parent directories, sets Unix permissions to `0o755` when `executable` is `true`
/// or `0o600` otherwise, flushes via `sync_all`, and swaps into place. On Windows, if replacing an
/// existing destination fails directly, moves the existing file to `<file_name>.old.<pid>` first
/// and rolls it back if the final rename fails.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8], executable: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}.{nanos}", std::process::id()));

    {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(if executable { 0o755 } else { 0o600 });
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(
            &tmp,
            fs::Permissions::from_mode(if executable { 0o755 } else { 0o600 }),
        );
    }

    let _ = executable;
    if let Err(err) = fs::rename(&tmp, path) {
        // Windows `MoveFileEx` via `fs::rename` can fail over an existing target in some contexts;
        // stage the previous file aside as `.old.<pid>` and restore it on error.
        if cfg!(windows) && path.exists() {
            let old = path.with_file_name(format!("{file_name}.old.{}", std::process::id()));
            let _ = fs::remove_file(&old);
            if fs::rename(path, &old).is_ok() {
                match fs::rename(&tmp, path) {
                    Ok(()) => {
                        let _ = fs::remove_file(&old);
                        return Ok(());
                    }
                    Err(e2) => {
                        let _ = fs::rename(&old, path);
                        let _ = fs::remove_file(&tmp);
                        return Err(e2);
                    }
                }
            }
        }
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Atomically writes UTF-8 `text` to `path` with non-executable (`0o600` on Unix) permissions.
pub fn atomic_write_string(path: &Path, text: &str) -> std::io::Result<()> {
    atomic_write_bytes(path, text.as_bytes(), false)
}

/// Serializes `value` as pretty-printed JSON with a trailing newline and writes it atomically to `path`.
pub fn atomic_write_json_pretty<T: serde::Serialize + ?Sized>(
    path: &Path,
    value: &T,
) -> std::io::Result<()> {
    let mut s = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    s.push('\n');
    atomic_write_string(path, &s)
}

/// Computes the lowercase 64-character SHA-256 hex digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Returns the crate's compile-time package version (`CARGO_PKG_VERSION`).
pub fn package_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Returns the current wall-clock timestamp in whole milliseconds since `UNIX_EPOCH` (or `0` on clock skew).
pub fn unix_millis_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
