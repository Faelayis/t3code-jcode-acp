use crate::core::paths::{
    atomic_write_bytes, env_with_fallback, non_empty_env, package_version, sha256_hex,
};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::cmp::Ordering;
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const REPO_SLUG: &str = "Faelayis/t3code-jcode-acp";
const BIN_NAME: &str = "t3code-jcode-acp";

#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    pub check: bool,
    pub force: bool,
    pub no_setup: bool,
    pub tag: Option<String>,
    pub help: bool,
}

pub fn print_update_help() {
    println!(
        "{BIN_NAME} update — Self-update native binary from GitHub Releases ({REPO_SLUG})

Usage:
  {BIN_NAME} update [options]

Options:
  --check, --dry-run   Check installed version vs GitHub Release without installing
  --force, -f          Reinstall even when already up to date
  --no-setup           Skip re-running `{BIN_NAME} install` after updating
  --tag=<vX.Y.Z>       Install a specific GitHub Release tag (default: latest)
  --version=<X.Y.Z>    Alias for --tag
  --help, -h           Show this help"
    );
}

pub fn parse_update_args(args: &[String]) -> Result<UpdateOptions, String> {
    let mut opts = UpdateOptions::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--help" | "-h" => opts.help = true,
            "--check" | "--dry-run" => opts.check = true,
            "--force" | "-f" => opts.force = true,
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

pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let parse = |ver: &str| {
        let clean = ver.trim().trim_start_matches(['v', 'V']);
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
    let pa = parse(a);
    let pb = parse(b);
    pa.0.cmp(&pb.0)
        .then_with(|| pa.1.cmp(&pb.1))
        .then_with(|| pa.2.cmp(&pb.2))
        .then_with(|| match (pa.3.is_empty(), pb.3.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => pa.3.cmp(&pb.3),
        })
}

#[derive(Debug, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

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

pub fn extract_binary_from_zip(archive_bytes: &[u8], exe_name: &str) -> Result<Vec<u8>, String> {
    let cursor = Cursor::new(archive_bytes);
    let mut zip = zip::ZipArchive::new(cursor).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        let mut file = zip.by_index(i).map_err(|e| e.to_string())?;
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

pub fn extract_binary_from_tar_gz(archive_bytes: &[u8], exe_name: &str) -> Result<Vec<u8>, String> {
    let gz = GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(gz);
    let entries = archive.entries().map_err(|e| e.to_string())?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| e.to_string())?;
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

pub fn parse_sha256_file(content: &str) -> Option<String> {
    content
        .split_whitespace()
        .next()
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
}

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

    let installed_version = package_version();
    let api_base = env_with_fallback("T3CODE_JCODE_RELEASE_API_URL", "JCODE_RELEASE_API_URL")
        .unwrap_or_else(|| format!("https://api.github.com/repos/{REPO_SLUG}/releases"));
    let api_base = api_base.trim_end_matches('/');

    let release_url = match opts.tag {
        Some(ref t) => {
            let normalized_tag = if t.starts_with('v') {
                t.clone()
            } else {
                format!("v{t}")
            };
            format!("{api_base}/tags/{normalized_tag}")
        }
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

    let release: GitHubRelease = match res.json().await {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Invalid GitHub Releases JSON response: {err}");
            return 1;
        }
    };

    let remote_ver = release.tag_name.trim_start_matches(['v', 'V']);
    let up_to_date = compare_semver(installed_version, remote_ver) != Ordering::Less;
    let Some(asset) = find_target_asset(&release.assets, target) else {
        eprintln!(
            "No release asset found for target {target} in {}",
            release.tag_name
        );
        return 1;
    };

    if opts.check {
        println!("Source:       github releases ({REPO_SLUG})");
        println!("Target:       {target}");
        println!("Installed:    v{installed_version}");
        println!("Latest:       {}", release.tag_name);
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
        return 0;
    }

    if up_to_date && !opts.force {
        println!(
            "{BIN_NAME} is already up to date (v{installed_version} >= {}). Use --force to reinstall.",
            release.tag_name
        );
        return 0;
    }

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

    let sha_asset_name = format!("{}.sha256", asset.name);
    if let Some(sha_asset) = release.assets.iter().find(|a| a.name == sha_asset_name) {
        if let Ok(r) = client.get(&sha_asset.browser_download_url).send().await
            && r.status().is_success()
            && let Ok(text) = r.text().await
            && let Some(expected) = parse_sha256_file(&text)
        {
            let actual = sha256_hex(&archive_bytes);
            if actual != expected {
                eprintln!(
                    "SHA-256 mismatch for {}: expected {expected}, got {actual}",
                    asset.name
                );
                return 1;
            }
        }
    }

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

    let target_exe = match env_with_fallback("T3CODE_JCODE_UPDATE_TARGET", "JCODE_UPDATE_TARGET") {
        Some(p) => std::path::PathBuf::from(p),
        None => match std::env::current_exe() {
            Ok(p) => p,
            Err(err) => {
                eprintln!("Cannot locate current executable: {err}");
                return 1;
            }
        },
    };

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

    if let Err(err) = atomic_write_bytes(&target_exe, &new_bin, true) {
        eprintln!("Failed replacing binary {}: {err}", target_exe.display());
        return 1;
    }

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

    println!("Updated {BIN_NAME} -> {} ({target}).", release.tag_name);
    0
}
