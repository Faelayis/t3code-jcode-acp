//! Self-updater (`t3code-jcode-acp update`): detects package-manager installs
//! (npm/Bun/pnpm/Yarn/Volta/mise/Cargo) to suggest native upgrade commands unless `--self` is set,
//! otherwise downloads GitHub Releases archives, verifies `.sha256`, extracts purely in Rust,
//! swaps binaries atomically, and re-runs `install`.

use crate::core::paths::{
    AppPaths, atomic_write_bytes, atomic_write_json_pretty, env_with_fallback, non_empty_env,
    package_version, resolve_home_dir, sha256_hex, unix_millis_now,
};
use chrono::{SecondsFormat, Utc};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// Relative filename under `<jcode_dir>` storing the latest provider update-check snapshot
/// consumed by patched T3 `server.asar` when the `providerUpdates` experiment is active.
pub const T3_UPDATE_CACHE_FILENAME: &str = "t3-update.json";
/// Maximum age (`1` hour in milliseconds) before background update checks query GitHub Releases again.
pub const T3_UPDATE_CACHE_TTL_MS: u64 = 60 * 60 * 1000;

/// GitHub `owner/repo` slug queried for release metadata and `cargo install --git` hints.
const REPO_SLUG: &str = "Faelayis/t3code-jcode-acp";
/// Base executable and unscoped npm package name.
const BIN_NAME: &str = "t3code-jcode-acp";

/// JavaScript/Node-ecosystem package manager detected from global installation layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsPackageManager {
    /// Global `npm` installation (`.../node_modules/...`).
    Npm,
    /// Global `bun` installation (`/.bun/install/global/`).
    Bun,
    /// Global `pnpm` store layout (`/.pnpm/` or `/pnpm/global/`).
    Pnpm,
    /// Global `yarn` installation (`/yarn/global/` or `/yarn/data/global/`).
    Yarn,
    /// `volta` toolchain shim/package directory (`/.volta/`).
    Volta,
    /// `mise` npm backend install directory (`/mise/installs/npm-`).
    Mise,
}

impl JsPackageManager {
    /// Returns the lowercase CLI command name for this package manager.
    pub fn as_str(self) -> &'static str {
        match self {
            JsPackageManager::Npm => "npm",
            JsPackageManager::Bun => "bun",
            JsPackageManager::Pnpm => "pnpm",
            JsPackageManager::Yarn => "yarn",
            JsPackageManager::Volta => "volta",
            JsPackageManager::Mise => "mise",
        }
    }
}

/// Package registry from which a JS-wrapped `t3code-jcode-acp` distribution was installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsRegistry {
    /// Default public npm registry (`https://registry.npmjs.org`).
    Npmjs,
    /// Scoped `@faelayis` package hosted on GitHub Packages (`https://npm.pkg.github.com`).
    GitHubPackages,
}

/// Package-manager vs standalone install classification used to guard against overwriting PM-managed binaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    /// Direct binary download (`cargo-dist` shell/PowerShell installer or manual placement).
    Standalone,
    /// Built and tracked by `cargo install` inside `<CARGO_HOME>/.crates2.json`.
    Cargo,
    /// Installed via a JavaScript package manager wrapping the prebuilt binary.
    JsPackageManager {
        /// Package manager that owns the global `node_modules` directory.
        manager: JsPackageManager,
        /// Unscoped (`t3code-jcode-acp`) or scoped (`@faelayis/t3code-jcode-acp`) package name.
        package_name: String,
        /// Upstream registry used to build accurate upgrade commands.
        registry: JsRegistry,
    },
}

impl InstallMethod {
    /// Formats a short human-readable description shown by `doctor` and `update --check`.
    pub fn label(&self) -> String {
        match self {
            InstallMethod::Standalone => "standalone".to_string(),
            InstallMethod::Cargo => "cargo".to_string(),
            InstallMethod::JsPackageManager {
                manager,
                package_name,
                registry,
            } => match registry {
                JsRegistry::Npmjs => format!("{} ({package_name})", manager.as_str()),
                JsRegistry::GitHubPackages => {
                    format!("{} ({package_name}, GitHub Packages)", manager.as_str())
                }
            },
        }
    }

    /// Returns `true` when overwriting the executable directly requires `--self`.
    pub fn is_package_managed(&self) -> bool {
        !matches!(self, InstallMethod::Standalone)
    }

    /// Builds recommended native upgrade commands for package-managed installs.
    ///
    /// Returns an empty list for `InstallMethod::Standalone`. When `target_version` is `Some`,
    /// pins the Cargo `--tag v<ver>` or npm `<pkg>@<ver>` spec; otherwise upgrades to latest/HEAD.
    /// Appends `t3code-jcode-acp install` unless `no_setup` is `true`.
    pub fn upgrade_commands(&self, target_version: Option<&str>, no_setup: bool) -> Vec<String> {
        let mut cmds = match self {
            InstallMethod::Standalone => return Vec::new(),
            InstallMethod::Cargo => {
                let base = match target_version {
                    Some(v) => format!(
                        "cargo install --git https://github.com/{REPO_SLUG}.git --tag v{} --force",
                        v.trim().trim_start_matches(['v', 'V'])
                    ),
                    None => {
                        format!("cargo install --git https://github.com/{REPO_SLUG}.git --force")
                    }
                };
                vec![base]
            }
            InstallMethod::JsPackageManager {
                manager,
                package_name,
                registry,
            } => {
                let ver_suffix = match target_version {
                    Some(v) => v.trim().trim_start_matches(['v', 'V']),
                    None => "latest",
                };
                let spec = format!("{package_name}@{ver_suffix}");
                // Direct npm/Bun/pnpm/Yarn commands take `--registry` for GitHub Packages;
                // Volta and mise follow their own configured npm registry settings.
                let reg_flag = match registry {
                    JsRegistry::Npmjs => "",
                    JsRegistry::GitHubPackages => " --registry=https://npm.pkg.github.com",
                };
                let cmd = match manager {
                    JsPackageManager::Npm => format!("npm install -g {spec}{reg_flag}"),
                    JsPackageManager::Bun => format!("bun add -g {spec}{reg_flag}"),
                    JsPackageManager::Pnpm => format!("pnpm add -g {spec}{reg_flag}"),
                    JsPackageManager::Yarn => format!("yarn global add {spec}{reg_flag}"),
                    JsPackageManager::Volta => format!("volta install {spec}"),
                    JsPackageManager::Mise => format!("mise use -g npm:{spec}"),
                };
                vec![cmd]
            }
        };
        if !no_setup {
            cmds.push(format!("{BIN_NAME} install"));
        }
        cmds
    }
}

/// Inspects up to 4 ancestor directories of `exe_path` for a matching `package.json`.
///
/// Covers `cargo-dist` npm layouts such as `<pkg>/node_modules/.bin_real/t3code-jcode-acp(.exe)`.
/// Returns `(package_name, registry)` when `"name"` matches `t3code-jcode-acp` or ends with
/// `"/t3code-jcode-acp"`, classifying `@faelayis/` scopes or `publishConfig.registry` URLs
/// referencing `npm.pkg.github.com` as `JsRegistry::GitHubPackages`.
fn read_package_json_identity(exe_path: &Path) -> Option<(String, JsRegistry)> {
    let scoped_suffix = format!("/{BIN_NAME}");
    // Walk `skip(1)` (immediate parent) through depth 4 to cover `.bin_real` / platform subdirs.
    for dir in exe_path.ancestors().skip(1).take(4) {
        let pkg_path = dir.join("package.json");
        let Ok(content) = fs::read_to_string(&pkg_path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) else {
            continue;
        };
        let Some(name) = val.get("name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if name == BIN_NAME || name.ends_with(&scoped_suffix) {
            let registry_url = val
                .get("publishConfig")
                .and_then(|v| v.get("registry"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let registry =
                if name.starts_with("@faelayis/") || registry_url.contains("npm.pkg.github.com") {
                    JsRegistry::GitHubPackages
                } else {
                    JsRegistry::Npmjs
                };
            return Some((name.to_string(), registry));
        }
    }
    None
}

/// Compares two directory paths after normalizing `/` separators and stripping trailing slashes.
///
/// Case-insensitive on Windows and case-sensitive on Unix platforms.
fn dirs_match(a: &Path, b: &Path) -> bool {
    let na = a.to_string_lossy().replace('\\', "/");
    let nb = b.to_string_lossy().replace('\\', "/");
    let ta = na.trim_end_matches('/');
    let tb = nb.trim_end_matches('/');
    if cfg!(windows) {
        ta.eq_ignore_ascii_case(tb)
    } else {
        ta == tb
    }
}

/// Classifies how `exe_path` was installed using explicit `cargo_home` and `receipt_path` inputs.
///
/// Detection order:
/// 1. Nearby `package.json` or `/node_modules/` path segment -> `InstallMethod::JsPackageManager`
///    (identifying Volta, mise, Bun, pnpm, Yarn, or npm and `@faelayis/` GitHub Packages scope).
/// 2. Existing `cargo-dist` standalone receipt (`receipt_path`) -> `InstallMethod::Standalone`.
///    Checked before `.crates2.json` because `cargo-dist` installs standalone binaries into
///    `CARGO_HOME/bin`, where a stale Cargo receipt could otherwise cause misclassification.
/// 3. Binary inside `<cargo_home>/bin` recorded in `<cargo_home>/.crates2.json` -> `InstallMethod::Cargo`.
/// 4. Fallback -> `InstallMethod::Standalone`.
pub fn detect_install_method(
    exe_path: &Path,
    cargo_home: Option<&Path>,
    receipt_path: Option<&Path>,
) -> InstallMethod {
    let norm = exe_path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let pkg_identity = read_package_json_identity(exe_path);

    // 1. JS package-manager installation (via nearby `package.json` or `node_modules` path).
    if pkg_identity.is_some() || norm.contains("/node_modules/") {
        let (package_name, registry) = match pkg_identity {
            Some(pair) => pair,
            None => {
                // Infer scoped GitHub Packages identity when `package.json` is absent (including pnpm `+` folders).
                if norm.contains("/@faelayis/t3code-jcode-acp/")
                    || norm.contains("/@faelayis+t3code-jcode-acp@")
                {
                    (format!("@faelayis/{BIN_NAME}"), JsRegistry::GitHubPackages)
                } else {
                    (BIN_NAME.to_string(), JsRegistry::Npmjs)
                }
            }
        };

        let manager = if norm.contains("/.volta/") || norm.contains("/volta/tools/image/packages/")
        {
            JsPackageManager::Volta
        } else if norm.contains("/mise/installs/npm-")
            || norm.contains("/.local/share/mise/installs/")
        {
            JsPackageManager::Mise
        } else if norm.contains("/.bun/install/global/") || norm.contains("/bun/install/global/") {
            JsPackageManager::Bun
        } else if norm.contains("/.pnpm/")
            || norm.contains("/pnpm/global/")
            || norm.contains("/pnpm-global/")
        {
            JsPackageManager::Pnpm
        } else if norm.contains("/yarn/global/")
            || norm.contains("/yarn/data/global/")
            || norm.contains("/.yarn/global/")
        {
            JsPackageManager::Yarn
        } else {
            JsPackageManager::Npm
        };

        return InstallMethod::JsPackageManager {
            manager,
            package_name,
            registry,
        };
    }

    // 2. Standalone `cargo-dist` installer receipt overrides Cargo `.crates2.json` detection
    // because `install.sh` / `install.ps1` also place binaries under `$CARGO_HOME/bin`.
    if receipt_path.is_some_and(|p| p.exists()) {
        return InstallMethod::Standalone;
    }

    // 3. Cargo install: binary lives in `<CARGO_HOME>/bin` and appears in `.crates2.json`.
    if let Some(ch) = cargo_home
        && exe_path
            .parent()
            .is_some_and(|parent| dirs_match(parent, &ch.join("bin")))
    {
        let crates_path = ch.join(".crates2.json");
        if let Ok(content) = fs::read_to_string(&crates_path)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&content)
            && val
                .get("installs")
                .and_then(|v| v.as_object())
                .is_some_and(|m| m.keys().any(|k| k.starts_with("t3code-jcode-acp ")))
        {
            return InstallMethod::Cargo;
        }
    }

    InstallMethod::Standalone
}

/// Detects the installation method for `exe_path` using the current process's `CARGO_HOME`
/// and platform-specific `cargo-dist` receipt path (`XDG_CONFIG_HOME` / `LOCALAPPDATA` on
/// Windows, or `XDG_CONFIG_HOME` / `~/.config` on Unix).
pub fn detect_current_install_method(exe_path: &Path) -> InstallMethod {
    let cargo_home = non_empty_env("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(resolve_home_dir().join(".cargo")));
    let receipt_path = if cfg!(windows) {
        non_empty_env("XDG_CONFIG_HOME")
            .or_else(|| non_empty_env("LOCALAPPDATA"))
            .map(|base| {
                PathBuf::from(base)
                    .join(BIN_NAME)
                    .join(format!("{BIN_NAME}-receipt.json"))
            })
    } else {
        Some(
            non_empty_env("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| resolve_home_dir().join(".config"))
                .join(BIN_NAME)
                .join(format!("{BIN_NAME}-receipt.json")),
        )
    };
    detect_install_method(exe_path, cargo_home.as_deref(), receipt_path.as_deref())
}

/// Parsed CLI options for `t3code-jcode-acp update`.
#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    /// Only query the release and report version/asset/upgrade info without downloading (`--check` / `--dry-run`).
    pub check: bool,
    /// Reinstall even when the installed version is `>=` the target GitHub Release (`--force` / `-f`).
    pub force: bool,
    /// Allow overwriting a package-manager-managed binary directly from GitHub Releases (`--self` / `--force-binary`).
    pub self_update: bool,
    /// Skip re-running `t3code-jcode-acp install` after replacing the binary (`--no-setup`).
    pub no_setup: bool,
    /// Include beta/prerelease GitHub Releases when resolving latest (`--beta` / `--pre` / `--prerelease`).
    pub prerelease: bool,
    /// Specific release tag or version string (`--tag` / `--version`); `None` queries `latest`.
    pub tag: Option<String>,
    /// Print CLI usage and exit immediately (`--help` / `-h`).
    pub help: bool,
}

/// Prints CLI usage and flags for `t3code-jcode-acp update` to stdout.
pub fn print_update_help() {
    println!(
        "{BIN_NAME} update — Self-update native binary from GitHub Releases ({REPO_SLUG})

Usage:
  {BIN_NAME} update [options]

Options:
  --check, --dry-run   Check installed version vs GitHub Release without installing
  --beta, --pre        Include beta/prerelease GitHub Releases (default: stable only)
  --force, -f          Reinstall even when already up to date
  --self               Force self-updating binary even when managed by a package manager
  --no-setup           Skip re-running `{BIN_NAME} install` after updating
  --tag=<vX.Y.Z>       Install a specific GitHub Release tag (default: latest)
  --version=<X.Y.Z>    Alias for --tag
  --help, -h           Show this help"
    );
}

/// Parses CLI arguments passed after `update` / `upgrade` into `UpdateOptions`.
///
/// Accepts `--check` / `--dry-run`, `--beta` / `--pre` / `--prerelease`, `--force` / `-f`,
/// `--self` / `--force-binary`, `--no-setup`, `--tag=<val>` / `--tag <val>`,
/// `--version=<val>` / `--version <val>`, and `--help` / `-h`.
/// Returns an `Err` message if a flag value is missing/empty or an unrecognized argument appears.
pub fn parse_update_args(args: &[String]) -> Result<UpdateOptions, String> {
    let mut opts = UpdateOptions::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--help" | "-h" => opts.help = true,
            "--check" | "--dry-run" => opts.check = true,
            "--beta" | "--pre" | "--prerelease" => opts.prerelease = true,
            "--force" | "-f" => opts.force = true,
            "--self" | "--force-binary" => opts.self_update = true,
            "--no-setup" => opts.no_setup = true,
            "--tag" | "--version" => {
                let Some(next) = args.get(i + 1) else {
                    return Err(format!("Missing value for {arg}"));
                };
                if next.starts_with('-') || next.trim().is_empty() {
                    return Err(format!("Missing value for {arg}"));
                }
                opts.tag = Some(next.trim().to_string());
                i += 1;
            }
            _ if arg.starts_with("--tag=") => {
                let val = arg.strip_prefix("--tag=").unwrap_or("").trim();
                if val.is_empty() {
                    return Err("Missing value for --tag".to_string());
                }
                opts.tag = Some(val.to_string());
            }
            _ if arg.starts_with("--version=") => {
                let val = arg.strip_prefix("--version=").unwrap_or("").trim();
                if val.is_empty() {
                    return Err("Missing value for --version".to_string());
                }
                opts.tag = Some(val.to_string());
            }
            _ => return Err(format!("Unknown option: {arg}")),
        }
        i += 1;
    }
    Ok(opts)
}

/// Maps the compile-time OS and architecture to the prebuilt `cargo-dist` Rust target triple.
///
/// Supports `x86_64-pc-windows-msvc`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`,
/// `aarch64-apple-darwin`, and `x86_64-apple-darwin`; returns `"unknown"` on other targets.
pub fn current_target_triple() -> &'static str {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else {
        "unknown"
    }
}

/// Compares two semantic version strings (`v0.1.2`, `0.2.0-beta.1`, `0.2.0-beta.10`, etc.).
///
/// Strips any leading `v`/`V`, compares `major.minor.patch` numerically (defaulting missing/invalid
/// segments to `0`), orders stable releases (`""` pre-release) greater than pre-releases, and
/// compares dot-separated pre-release identifiers numerically when both are digits (SemVer 2.0.0).
pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let parse = |ver: &str| {
        let clean = ver.trim().trim_start_matches(['v', 'V']);
        let clean = clean.split_once('+').map_or(clean, |(c, _)| c);
        let (core, pre) = match clean.split_once('-') {
            Some((c, p)) => (c, p),
            None => (clean, ""),
        };
        let nums: Vec<u64> = core
            .split('.')
            .map(|n| n.parse::<u64>().unwrap_or(0))
            .collect();
        (
            *nums.first().unwrap_or(&0),
            *nums.get(1).unwrap_or(&0),
            *nums.get(2).unwrap_or(&0),
            pre.to_string(),
        )
    };
    let compare_prerelease = |a: &str, b: &str| -> Ordering {
        let a_parts: Vec<&str> = a.split('.').collect();
        let b_parts: Vec<&str> = b.split('.').collect();
        for (pa, pb) in a_parts.iter().zip(b_parts.iter()) {
            let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
                (Ok(na), Ok(nb)) => na.cmp(&nb),
                (Ok(_), Err(_)) => Ordering::Less,
                (Err(_), Ok(_)) => Ordering::Greater,
                (Err(_), Err(_)) => pa.cmp(pb),
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a_parts.len().cmp(&b_parts.len())
    };
    let pa = parse(a);
    let pb = parse(b);
    pa.0.cmp(&pb.0)
        .then_with(|| pa.1.cmp(&pb.1))
        .then_with(|| pa.2.cmp(&pb.2))
        .then_with(|| match (pa.3.is_empty(), pb.3.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => compare_prerelease(&pa.3, &pb.3),
        })
}

/// Single asset entry from the GitHub Releases API JSON payload.
#[derive(Debug, Deserialize)]
pub struct ReleaseAsset {
    /// Asset filename (for example `t3code-jcode-acp-x86_64-pc-windows-msvc.zip`).
    pub name: String,
    /// Direct HTTPS download URL for this release asset.
    pub browser_download_url: String,
}

/// Subset of fields deserialized from a GitHub Releases API response.
#[derive(Debug, Deserialize)]
pub struct GitHubRelease {
    /// Git tag name associated with the release (for example `v0.1.2` or `v0.2.0-beta.1`).
    pub tag_name: String,
    /// Whether this GitHub Release is still an unpublished draft.
    #[serde(default)]
    pub draft: bool,
    /// Whether this GitHub Release is marked as a prerelease.
    #[serde(default)]
    pub prerelease: bool,
    /// Release artifacts attached to the tag (archives and `.sha256` checksum sidecars).
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

/// Selects the highest SemVer non-draft release from a GitHub Releases list.
pub fn select_latest_release(releases: Vec<GitHubRelease>) -> Option<GitHubRelease> {
    releases
        .into_iter()
        .filter(|r| !r.draft && !r.tag_name.trim().is_empty())
        .max_by(|a, b| compare_semver(&a.tag_name, &b.tag_name))
}

/// Selects the prebuilt archive asset matching `target` from `assets`.
///
/// Chooses `.zip` when `target` contains `"windows"` and `.tar.gz` otherwise, skipping `.sha256`
/// checksum sidecar files.
pub fn find_target_asset<'a>(assets: &'a [ReleaseAsset], target: &str) -> Option<&'a ReleaseAsset> {
    let archive_ext = if target.contains("windows") {
        ".zip"
    } else {
        ".tar.gz"
    };
    assets.iter().find(|a| {
        a.name.contains(target) && a.name.ends_with(archive_ext) && !a.name.ends_with(".sha256")
    })
}

/// Extracts `exe_name` purely in-memory from a `.zip` archive byte slice.
///
/// Matches entries by filename regardless of nested archive subdirectories (such as
/// `t3code-jcode-acp-<triple>/`) using case-insensitive comparison for Windows compatibility.
pub fn extract_binary_from_zip(archive_bytes: &[u8], exe_name: &str) -> Result<Vec<u8>, String> {
    let cursor = Cursor::new(archive_bytes);
    let mut zip = zip::ZipArchive::new(cursor).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        let mut file = zip.by_index(i).map_err(|e| e.to_string())?;
        if !file.is_file() {
            continue;
        }
        let name_cow = file.name().map_err(|e| e.to_string())?;
        let fname = Path::new(name_cow.as_ref())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if fname.eq_ignore_ascii_case(exe_name) {
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            return Ok(buf);
        }
    }
    Err(format!("Binary \"{exe_name}\" not found in zip archive"))
}

/// Extracts `exe_name` purely in-memory from a `.tar.gz` archive byte slice.
///
/// Streams gzip decompression into `tar::Archive` and matches the entry's basename regardless of
/// top-level archive directory prefix.
pub fn extract_binary_from_tar_gz(archive_bytes: &[u8], exe_name: &str) -> Result<Vec<u8>, String> {
    let gz = GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(gz);
    let entries = archive.entries().map_err(|e| e.to_string())?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| e.to_string())?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?;
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if fname == exe_name {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            return Ok(buf);
        }
    }
    Err(format!("Binary \"{exe_name}\" not found in tar.gz archive"))
}

/// Parses the leading 64-character lowercase SHA-256 hex digest from a `.sha256` sidecar file.
///
/// Accepts `sha256sum`-style `"<hex>  <filename>"` or bare hex digests and returns `None` if the
/// first whitespace-delimited token is not 64 ASCII hex digits.
pub fn parse_sha256_file(content: &str) -> Option<String> {
    content
        .split_whitespace()
        .next()
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
}

/// Cached update-check metadata persisted at `<jcode_dir>/t3-update.json` for T3 Code's
/// `Provider update checks` UI (`versionAdvisory` + one-click `Update now` / `Update all`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3ProviderUpdateSnapshot {
    /// RFC 3339 UTC timestamp when GitHub Releases was queried.
    pub checked_at: String,
    /// Unix epoch timestamp (milliseconds) used for TTL freshness checks.
    pub checked_at_ms: u64,
    /// Installed `t3code-jcode-acp` semantic version observed when writing this cache.
    pub current_version: String,
    /// Latest available `t3code-jcode-acp` semantic version (without leading `v`).
    pub latest_version: String,
    /// `true` for standalone installs where T3 Code can execute `t3code-jcode-acp update` directly.
    pub can_update: bool,
    /// Primary upgrade command displayed in T3 Code's version advisory popover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_command: Option<String>,
    /// Package-manager upgrade command shown for manual-only installs (never executed by T3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_command: Option<String>,
    /// Human-readable install classification (`"standalone"`, `"cargo"`, `"bun (...)"`, etc.).
    pub install_method: String,
}

/// Returns the cache path `<jcode_dir>/t3-update.json`.
pub fn update_cache_path(jcode_dir: &Path) -> PathBuf {
    jcode_dir.join(T3_UPDATE_CACHE_FILENAME)
}

/// Builds a `T3ProviderUpdateSnapshot` from version strings and detected install method.
pub fn build_update_snapshot(
    installed_version: &str,
    latest_version: &str,
    install_method: &InstallMethod,
    no_setup: bool,
) -> T3ProviderUpdateSnapshot {
    let checked_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let checked_at_ms = unix_millis_now();
    let current = installed_version
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let latest = latest_version
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let can_update = !install_method.is_package_managed();
    let (update_command, manual_command) = if can_update {
        (Some(format!("{BIN_NAME} update")), None)
    } else {
        let cmd = install_method
            .upgrade_commands(None, no_setup)
            .into_iter()
            .next();
        (cmd.clone(), cmd)
    };
    T3ProviderUpdateSnapshot {
        checked_at,
        checked_at_ms,
        current_version: current,
        latest_version: latest,
        can_update,
        update_command,
        manual_command,
        install_method: install_method.label(),
    }
}

/// Loads `<jcode_dir>/t3-update.json` if present and valid.
pub fn load_update_snapshot(jcode_dir: &Path) -> Option<T3ProviderUpdateSnapshot> {
    let raw = fs::read_to_string(update_cache_path(jcode_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Atomically writes `snapshot` to `<jcode_dir>/t3-update.json`.
pub fn save_update_snapshot(
    jcode_dir: &Path,
    snapshot: &T3ProviderUpdateSnapshot,
) -> std::io::Result<()> {
    atomic_write_json_pretty(&update_cache_path(jcode_dir), snapshot)
}

/// Process-wide set of `jcode_dir` paths currently running a background GitHub Releases check.
static IN_FLIGHT_UPDATE_CHECKS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Schedules a non-blocking GitHub Releases check on Tokio to refresh `<jcode_dir>/t3-update.json`.
///
/// Returns immediately when T3 Code's `enableProviderUpdateChecks` setting is `false`, when a
/// fresh cache (newer than `T3_UPDATE_CACHE_TTL_MS` for the current binary version) already
/// exists, or when an in-flight check for `jcode_dir` is already running.
pub fn maybe_background_refresh_update_check(jcode_dir: &Path, t3_dir: &Path) {
    if !crate::core::config::read_t3_provider_update_checks_enabled(t3_dir) {
        return;
    }
    let installed_version = package_version();
    if let Some(existing) = load_update_snapshot(jcode_dir) {
        let now = unix_millis_now();
        if now.saturating_sub(existing.checked_at_ms) < T3_UPDATE_CACHE_TTL_MS
            && existing.current_version == installed_version
            && !existing.latest_version.is_empty()
        {
            return;
        }
    }
    let dir_buf = jcode_dir.to_path_buf();
    {
        let mut guard = IN_FLIGHT_UPDATE_CHECKS
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !guard.insert(dir_buf.clone()) {
            return;
        }
    }
    tokio::spawn(async move {
        let _ = refresh_update_snapshot_once(&dir_buf).await;
        let mut guard = IN_FLIGHT_UPDATE_CHECKS
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(&dir_buf);
    });
}

/// Queries GitHub Releases once (8s timeout) and persists `<jcode_dir>/t3-update.json`.
async fn refresh_update_snapshot_once(jcode_dir: &Path) -> Option<T3ProviderUpdateSnapshot> {
    let installed_version = package_version();
    let api_base = env_with_fallback("T3CODE_JCODE_RELEASE_API_URL", "JCODE_RELEASE_API_URL")
        .unwrap_or_else(|| format!("https://api.github.com/repos/{REPO_SLUG}/releases"));
    let release_url = format!("{}/latest", api_base.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .user_agent(format!("{BIN_NAME}/{installed_version}"))
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    let mut req = client
        .get(&release_url)
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = env_with_fallback("GITHUB_TOKEN", "GH_TOKEN") {
        req = req.bearer_auth(token);
    }
    let res = req.send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let release: GitHubRelease = res.json().await.ok()?;
    let remote_ver = release.tag_name.trim_start_matches(['v', 'V']);
    if remote_ver.is_empty() {
        return None;
    }
    let target_exe = env_with_fallback("T3CODE_JCODE_UPDATE_TARGET", "JCODE_UPDATE_TARGET")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok());
    let install_method = target_exe
        .as_deref()
        .map(detect_current_install_method)
        .unwrap_or(InstallMethod::Standalone);
    let snapshot = build_update_snapshot(installed_version, remote_ver, &install_method, false);
    let _ = save_update_snapshot(jcode_dir, &snapshot);
    Some(snapshot)
}

/// Executes `t3code-jcode-acp update` / `upgrade` and returns a process exit code.
///
/// Workflow:
/// 1. Parse CLI options (`--help`, `--check`, `--force`, `--self`, `--no-setup`, `--tag`/`--version`).
/// 2. Query GitHub Releases (`latest` or `tags/v<tag>`, overridable via `T3CODE_JCODE_RELEASE_API_URL`
///    / `JCODE_RELEASE_API_URL`, using `GITHUB_TOKEN` / `GH_TOKEN` if set) and locate the target archive.
/// 3. Classify how the target executable (`T3CODE_JCODE_UPDATE_TARGET` / `JCODE_UPDATE_TARGET` or
///    `current_exe()`) was installed. Under `--check`, print status and exit `0`.
/// 4. Exit `0` early if already up to date unless `--force` is set; refuse overwriting
///    package-manager-managed binaries unless `--self` is set (printing native upgrade commands).
/// 5. Download the archive, verify `<asset>.sha256` when published, extract the binary in pure Rust,
///    clean stale `.old.*` backups, replace the executable atomically via `atomic_write_bytes`, and
///    invoke `<target_exe> install` unless `--no-setup` was passed.
pub async fn run_update(args: &[String]) -> i32 {
    let opts = match parse_update_args(args) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    if opts.help {
        print_update_help();
        return 0;
    }

    let target = current_target_triple();
    if target == "unknown" {
        eprintln!(
            "Unsupported target platform ({}-{}) for prebuilt binary update.",
            std::env::consts::ARCH,
            std::env::consts::OS
        );
        return 1;
    }

    // Build GitHub Releases API endpoint, honoring override env vars used by mirrors and tests.
    let installed_version = package_version();
    let api_base = env_with_fallback("T3CODE_JCODE_RELEASE_API_URL", "JCODE_RELEASE_API_URL")
        .unwrap_or_else(|| format!("https://api.github.com/repos/{REPO_SLUG}/releases"));
    let api_base = api_base.trim_end_matches('/');

    let query_list = opts.tag.is_none() && opts.prerelease;
    let release_url = match opts.tag {
        Some(ref t) => {
            let normalized_tag = if t.starts_with('v') {
                t.clone()
            } else {
                format!("v{t}")
            };
            format!("{api_base}/tags/{normalized_tag}")
        }
        None if opts.prerelease => format!("{api_base}?per_page=30"),
        None => format!("{api_base}/latest"),
    };

    let client = match reqwest::Client::builder()
        .user_agent(format!("{BIN_NAME}/{installed_version}"))
        .timeout(Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            eprintln!("Failed to initialize HTTP client: {err}");
            return 1;
        }
    };

    let mut req = client
        .get(&release_url)
        .header("Accept", "application/vnd.github+json");
    // Attach GitHub token if present to avoid unauthenticated API rate limits.
    if let Some(tok) = non_empty_env("GITHUB_TOKEN").or_else(|| non_empty_env("GH_TOKEN")) {
        req = req.bearer_auth(tok);
    }

    let res = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Failed to query GitHub Releases ({release_url}): {err}");
            return 1;
        }
    };
    if !res.status().is_success() {
        eprintln!(
            "GitHub Releases returned HTTP {} for {}",
            res.status().as_u16(),
            release_url
        );
        return 1;
    }

    let release: GitHubRelease = if query_list {
        let releases: Vec<GitHubRelease> = match res.json().await {
            Ok(list) => list,
            Err(err) => {
                eprintln!("Invalid GitHub Releases JSON response: {err}");
                return 1;
            }
        };
        let Some(selected) = select_latest_release(releases) else {
            eprintln!("No published GitHub Releases found at {release_url}");
            return 1;
        };
        selected
    } else {
        match res.json().await {
            Ok(r) => r,
            Err(err) => {
                eprintln!("Invalid GitHub Releases JSON response: {err}");
                return 1;
            }
        }
    };

    // Compare installed version against the release tag and pick the archive for this host triple.
    let remote_ver = release.tag_name.trim_start_matches(['v', 'V']);
    let up_to_date = compare_semver(installed_version, remote_ver) != Ordering::Less;
    let Some(asset) = find_target_asset(&release.assets, target) else {
        eprintln!(
            "No release asset found for target {target} in {}",
            release.tag_name
        );
        return 1;
    };

    // Allow tests or custom wrappers to redirect which binary on disk is inspected and replaced.
    let target_exe = match env_with_fallback("T3CODE_JCODE_UPDATE_TARGET", "JCODE_UPDATE_TARGET") {
        Some(p) => PathBuf::from(p),
        None => match std::env::current_exe() {
            Ok(p) => p,
            Err(err) => {
                eprintln!("Cannot locate current executable: {err}");
                return 1;
            }
        },
    };
    let install_method = detect_current_install_method(&target_exe);
    let suggested_ver = if opts.tag.is_some() || (opts.prerelease && release.prerelease) {
        Some(remote_ver)
    } else {
        None
    };

    let paths = AppPaths::from_env();
    let check_snapshot = build_update_snapshot(
        installed_version,
        remote_ver,
        &install_method,
        opts.no_setup,
    );
    let _ = save_update_snapshot(&paths.jcode_dir, &check_snapshot);

    if opts.check {
        println!("Source:       github releases ({REPO_SLUG})");
        println!("Install:      {}", install_method.label());
        println!("Target:       {target}");
        println!("Installed:    v{installed_version}");
        if release.prerelease {
            println!("Latest:       {} (prerelease)", release.tag_name);
        } else {
            println!("Latest:       {}", release.tag_name);
        }
        println!(
            "Status:       {}",
            if up_to_date {
                "Up to date"
            } else {
                "Update available"
            }
        );
        println!("Asset:        {}", asset.name);
        println!("Download URL: {}", asset.browser_download_url);
        if install_method.is_package_managed() {
            let cmds = install_method.upgrade_commands(suggested_ver, opts.no_setup);
            for (idx, cmd) in cmds.iter().enumerate() {
                if idx == 0 {
                    println!("Upgrade via:  {cmd}");
                } else {
                    println!("              {cmd}");
                }
            }
        }
        return 0;
    }

    if up_to_date && !opts.force {
        println!(
            "{BIN_NAME} is already up to date (v{installed_version} >= {}). Use --force to reinstall.",
            release.tag_name
        );
        return 0;
    }

    // Refuse silently overwriting npm/Bun/pnpm/Yarn/Volta/mise/Cargo binaries unless `--self` is explicit.
    if install_method.is_package_managed() && !opts.self_update {
        let cmds = install_method.upgrade_commands(suggested_ver, opts.no_setup);
        eprintln!(
            "{BIN_NAME} is managed by {} (v{installed_version} -> {}).",
            install_method.label(),
            release.tag_name
        );
        eprintln!("Run your package manager to update:");
        for cmd in cmds {
            eprintln!("  {cmd}");
        }
        eprintln!(
            "Or pass --self to overwrite {} directly from GitHub Releases.",
            target_exe.display()
        );
        return 1;
    }

    // Download the selected archive (longer 120s timeout for slower links).
    println!("Downloading {} ({})...", asset.name, release.tag_name);
    let archive_bytes = match client
        .get(&asset.browser_download_url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.bytes().await {
            Ok(b) => b.to_vec(),
            Err(err) => {
                eprintln!("Failed reading archive body: {err}");
                return 1;
            }
        },
        Ok(r) => {
            eprintln!(
                "Failed downloading {}: HTTP {}",
                asset.name,
                r.status().as_u16()
            );
            return 1;
        }
        Err(err) => {
            eprintln!("Failed downloading {}: {err}", asset.name);
            return 1;
        }
    };

    // Verify SHA-256 against `<asset>.sha256` whenever the sidecar artifact is published (fail-closed).
    let sha_asset_name = format!("{}.sha256", asset.name);
    if let Some(sha_asset) = release.assets.iter().find(|a| a.name == sha_asset_name) {
        let sha_res = match client.get(&sha_asset.browser_download_url).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                eprintln!(
                    "Failed downloading {}: HTTP {}",
                    sha_asset.name,
                    r.status().as_u16()
                );
                return 1;
            }
            Err(err) => {
                eprintln!("Failed downloading {}: {err}", sha_asset.name);
                return 1;
            }
        };
        let sha_text = match sha_res.text().await {
            Ok(t) => t,
            Err(err) => {
                eprintln!("Failed reading {}: {err}", sha_asset.name);
                return 1;
            }
        };
        let Some(expected) = parse_sha256_file(&sha_text) else {
            eprintln!("Invalid SHA-256 sidecar format in {}", sha_asset.name);
            return 1;
        };
        let actual = sha256_hex(&archive_bytes);
        if actual != expected {
            eprintln!(
                "SHA-256 mismatch for {}: expected {expected}, got {actual}",
                asset.name
            );
            return 1;
        }
    }

    // Extract the binary bytes purely in memory using `zip` or `flate2` + `tar`.
    let exe_name = if cfg!(windows) {
        "t3code-jcode-acp.exe"
    } else {
        "t3code-jcode-acp"
    };
    let new_bin = if asset.name.ends_with(".zip") {
        extract_binary_from_zip(&archive_bytes, exe_name)
    } else {
        extract_binary_from_tar_gz(&archive_bytes, exe_name)
    };
    let new_bin = match new_bin {
        Ok(b) => b,
        Err(err) => {
            eprintln!("Failed extracting {exe_name} from {}: {err}", asset.name);
            return 1;
        }
    };

    // Clean up any leftover `<exe>.old.*` backup files left by prior Windows self-replacements.
    if let Some(parent) = target_exe.parent()
        && let Some(fname) = target_exe.file_name().and_then(|s| s.to_str())
        && let Ok(entries) = fs::read_dir(parent)
    {
        let prefix = format!("{fname}.old.");
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    // Atomically write the new executable (`atomic_write_bytes` renames the running `.exe` aside on Windows).
    if let Err(err) = atomic_write_bytes(&target_exe, &new_bin, true) {
        eprintln!("Failed replacing binary {}: {err}", target_exe.display());
        return 1;
    }

    // Re-run `install` using the newly replaced binary so `agy-shim`, settings, and caches stay in sync.
    if !opts.no_setup {
        let status = Command::new(&target_exe).args(["install"]).status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => return s.code().unwrap_or(1),
            Err(err) => {
                eprintln!("Failed running install on updated binary: {err}");
                return 1;
            }
        }
    }

    let updated_snapshot =
        build_update_snapshot(remote_ver, remote_ver, &install_method, opts.no_setup);
    let _ = save_update_snapshot(&paths.jcode_dir, &updated_snapshot);

    println!("Updated {BIN_NAME} -> {} ({target}).", release.tag_name);
    0
}
