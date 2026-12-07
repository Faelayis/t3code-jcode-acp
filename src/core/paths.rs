use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub home_dir: PathBuf,
    pub local_appdata: PathBuf,
    pub appdata: PathBuf,
    pub t3_dir: PathBuf,
    pub jcode_dir: PathBuf,
    pub jcode_bin: String,
    pub agy_bin: String,
    pub agy_shim_path: PathBuf,
}

impl AppPaths {
    pub fn from_env() -> Self {
        let home_dir = resolve_home_dir();
        let local_appdata = non_empty_env("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join("AppData").join("Local"));
        let appdata = non_empty_env("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join("AppData").join("Roaming"));
        let t3_dir = non_empty_env("T3_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join(".t3"));
        let jcode_dir = non_empty_env("JCODE_HOME")
            .map(PathBuf::from)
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

        let agy_bin = non_empty_env("AGY_BIN").unwrap_or_else(|| {
            resolve_default_bin(
                &local_appdata.join("agy").join("bin").join("agy.exe"),
                &[
                    home_dir.join(".local").join("bin").join("agy"),
                    PathBuf::from("/usr/local/bin/agy"),
                    PathBuf::from("agy"),
                ],
            )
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

pub fn env_with_fallback(primary: &str, legacy: &str) -> Option<String> {
    non_empty_env(primary).or_else(|| non_empty_env(legacy))
}

pub fn resolve_home_dir() -> PathBuf {
    if cfg!(windows) {
        non_empty_env("USERPROFILE")
            .or_else(|| non_empty_env("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        non_empty_env("HOME")
            .or_else(|| non_empty_env("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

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

pub fn is_windows_batch_shim(file_path: &str, is_windows: bool) -> bool {
    if !is_windows {
        return false;
    }
    let lower = file_path.trim().to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

fn is_executable_file(candidate: &Path, is_windows: bool) -> bool {
    let Ok(meta) = fs::metadata(candidate) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        return true;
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

#[derive(Debug, Clone, Default)]
pub struct CommandSearchEnv {
    pub path_env: String,
    pub home_dir: Option<String>,
    pub bun_install: Option<String>,
    pub cargo_home: Option<String>,
    pub appdata: Option<String>,
    pub local_appdata: Option<String>,
}

impl CommandSearchEnv {
    pub fn from_process() -> Self {
        let path_env = env::vars()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| v)
            .unwrap_or_default();
        Self {
            path_env,
            home_dir: non_empty_env("USERPROFILE").or_else(|| non_empty_env("HOME")),
            bun_install: non_empty_env("BUN_INSTALL"),
            cargo_home: non_empty_env("CARGO_HOME"),
            appdata: non_empty_env("APPDATA"),
            local_appdata: non_empty_env("LOCALAPPDATA"),
        }
    }
}

/// Resolve a CLI command on PATH plus well-known package manager / Cargo bin dirs.
/// Within each directory on Windows, checks `.exe` before `.cmd`/`.bat` so native binaries win.
pub fn resolve_command_on_path(
    command_name: &str,
    search_env: &CommandSearchEnv,
    is_windows: bool,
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
    if let Some(cargo) = &search_env.cargo_home {
        extra_dirs.push(PathBuf::from(cargo).join("bin"));
    }
    if let Some(bun) = &search_env.bun_install {
        extra_dirs.push(PathBuf::from(bun).join("bin"));
    }
    if let Some(home) = &search_env.home_dir {
        let h = PathBuf::from(home);
        extra_dirs.push(h.join(".cargo").join("bin"));
        extra_dirs.push(h.join(".local").join("bin"));
        extra_dirs.push(h.join(".bun").join("bin"));
        if is_windows {
            extra_dirs.push(h.join("scoop").join("shims"));
        }
    }
    if is_windows {
        if let Some(appdata) = &search_env.appdata {
            extra_dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(local) = &search_env.local_appdata {
            let l = PathBuf::from(local);
            extra_dirs.push(l.join("pnpm"));
            extra_dirs.push(l.join("Volta").join("bin"));
            extra_dirs.push(l.join("Programs").join("nodejs"));
        }
    } else {
        extra_dirs.push(PathBuf::from("/usr/local/bin"));
        extra_dirs.push(PathBuf::from("/opt/homebrew/bin"));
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

    let has_ext = trimmed
        .rsplit_once('.')
        .is_some_and(|(_, ext)| !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()));

    let exts: &[&str] = if is_windows {
        if has_ext {
            &[""]
        } else {
            &[".exe", "", ".cmd", ".bat"]
        }
    } else {
        &[""]
    };

    for dir in ordered_dirs {
        for ext in exts {
            let candidate = dir.join(format!("{trimmed}{ext}"));
            if is_executable_file(&candidate, is_windows) {
                return Some(candidate);
            }
        }
    }
    None
}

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

pub fn atomic_write_string(path: &Path, text: &str) -> std::io::Result<()> {
    atomic_write_bytes(path, text.as_bytes(), false)
}

pub fn atomic_write_json_pretty<T: serde::Serialize + ?Sized>(
    path: &Path,
    value: &T,
) -> std::io::Result<()> {
    let mut s = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    s.push('\n');
    atomic_write_string(path, &s)
}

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

pub fn package_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn unix_millis_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
