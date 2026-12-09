use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use t3code_jcode_acp::commands::setup::{
    ResolveSetupCommandsParams, SetupCommandMode, model_cache_paths, resolve_setup_commands,
};
use t3code_jcode_acp::commands::update::{
    GitHubRelease, InstallMethod, JsPackageManager, JsRegistry, compare_semver,
    detect_install_method, parse_update_args, select_latest_release,
};
use t3code_jcode_acp::core::paths::{AppPaths, CommandSearchEnv};

fn make_temp_dir(prefix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn bin_exe() -> &'static str {
    env!("CARGO_BIN_EXE_t3code-jcode-acp")
}

#[test]
fn cli_help_and_version() {
    let help = Command::new(bin_exe()).arg("--help").output().unwrap();
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("t3code-jcode-acp install"));
    assert!(stdout.contains("mcp-bridge"));

    let ver = Command::new(bin_exe()).arg("--version").output().unwrap();
    assert!(ver.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ver.stdout).trim(),
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn resolve_setup_commands_handles_bare_cmd_rejection_and_explicit() {
    let tmp = make_temp_dir("t3j-resolve-cmds");
    let bin_dir = tmp.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    // Windows .cmd shim rejection
    let cmd_shim = bin_dir.join("t3code-jcode-acp.cmd");
    fs::write(&cmd_shim, "@echo off\r\n").unwrap();
    let search_env = CommandSearchEnv {
        path_env: bin_dir.to_string_lossy().into_owned(),
        ..CommandSearchEnv::default()
    };
    let res_cmd = resolve_setup_commands(&ResolveSetupCommandsParams {
        use_binary_path: false,
        search_env: &search_env,
        current_exe: "C:\\bin\\t3code-jcode-acp.exe",
        is_windows: true,
    });
    assert_eq!(res_cmd.mode, SetupCommandMode::BinaryFallbackCmd);
    assert_eq!(res_cmd.acp_command_path, "C:\\bin\\t3code-jcode-acp.exe");
    assert!(res_cmd.warning.is_some());

    // Native executable on PATH -> bare binary
    let exe_bin = bin_dir.join(if cfg!(windows) {
        "t3code-jcode-acp.exe"
    } else {
        "t3code-jcode-acp"
    });
    fs::write(&exe_bin, "binary").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let res_bare = resolve_setup_commands(&ResolveSetupCommandsParams {
        use_binary_path: false,
        search_env: &search_env,
        current_exe: "/bin/t3code-jcode-acp",
        is_windows: cfg!(windows),
    });
    assert_eq!(res_bare.mode, SetupCommandMode::BareBin);
    assert_eq!(res_bare.acp_command_path, "t3code-jcode-acp");
    assert_eq!(res_bare.mcp_command, "t3code-jcode-acp");
    assert_eq!(res_bare.mcp_args, vec!["mcp-bridge".to_string()]);

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn install_doctor_config_clear_and_uninstall_preserve_other_settings() {
    let tmp = make_temp_dir("t3j-cmd-lifecycle");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&home).unwrap();

    fs::write(
        t3_dir.join("userdata").join("settings.json"),
        serde_json::to_string(&json!({
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "enabled": true }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        jcode_dir.join("mcp.json"),
        serde_json::to_string(&json!({
            "servers": {
                "chrome-use": { "command": "chrome-use", "args": ["mcp"] }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        jcode_dir.join("antigravity_oauth.json"),
        "{\"email\":\"keep@example.com\"}",
    )
    .unwrap();

    // install
    let inst = Command::new(bin_exe())
        .args(["install", "--no-models-dev", "--use-binary-path"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(
        inst.status.success(),
        "{}",
        String::from_utf8_lossy(&inst.stderr)
    );
    let inst_out = String::from_utf8_lossy(&inst.stdout);
    assert!(inst_out.contains("Configured J-Code ACP for T3 Code:"));
    assert!(
        jcode_dir
            .join("bin")
            .join(if cfg!(windows) {
                "agy-shim.exe"
            } else {
                "agy-shim"
            })
            .exists()
    );

    // verify settings + mcp preserved unrelated entries
    let t3_json: Value = serde_json::from_str(
        &fs::read_to_string(t3_dir.join("userdata").join("settings.json")).unwrap(),
    )
    .unwrap();
    assert!(t3_json["providerInstances"]["antigravity"].is_object());
    assert_eq!(
        t3_json["providerInstances"]["jcode"]["driver"],
        "acpRegistry"
    );
    assert_eq!(
        t3_json["providerInstances"]["jcode"]["displayName"],
        "Jcode"
    );

    let mcp_json: Value =
        serde_json::from_str(&fs::read_to_string(jcode_dir.join("mcp.json")).unwrap()).unwrap();
    assert!(mcp_json["servers"]["chrome-use"].is_object());
    assert_eq!(mcp_json["servers"]["t3-code"]["args"][0], "mcp-bridge");

    // config disable, show, reset, and removed source subcommand
    let cfg_set = Command::new(bin_exe())
        .args(["config", "disable", "zai"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(cfg_set.status.success());

    let cfg_show = Command::new(bin_exe())
        .args(["config", "show"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    let cfg_show_out = String::from_utf8_lossy(&cfg_show.stdout);
    assert!(cfg_show_out.contains("Disabled Providers: zai"));
    assert!(!cfg_show_out.contains("Account Source"));

    let cfg_reset = Command::new(bin_exe())
        .args(["config", "reset"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(cfg_reset.status.success());

    let cfg_removed_source = Command::new(bin_exe())
        .args(["config", "source", "t3"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(!cfg_removed_source.status.success());

    // doctor
    let doc = Command::new(bin_exe())
        .args(["doctor"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(doc.status.success());
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(doc_out.contains("t3code-jcode-acp v"));
    assert!(doc_out.contains("installed"));

    // doctor reports experiments enabled through T3 provider Arguments (settings.json), not only
    // through acp-config.json.
    let settings_path = t3_dir.join("userdata").join("settings.json");
    let mut settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    settings["providerInstances"]["jcode"]["config"]["commandArgs"] =
        json!(["--experiment=autorestart"]);
    fs::write(&settings_path, serde_json::to_string(&settings).unwrap()).unwrap();
    let doc_exp = Command::new(bin_exe())
        .args(["doctor"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(doc_exp.status.success());
    assert!(
        String::from_utf8_lossy(&doc_exp.stdout)
            .contains("enabled via T3 Arguments [--experiment=autorestart]")
    );

    // clear
    fs::write(jcode_dir.join("acp-model-catalog-cache.json"), "{}").unwrap();
    let clr = Command::new(bin_exe())
        .args(["clear"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(clr.status.success());
    assert!(!jcode_dir.join("acp-model-catalog-cache.json").exists());

    // uninstall --dry-run preserves jcode wiring
    let un_dry = Command::new(bin_exe())
        .args(["uninstall", "--dry-run"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(un_dry.status.success());
    let t3_after_dry: Value = serde_json::from_str(
        &fs::read_to_string(t3_dir.join("userdata").join("settings.json")).unwrap(),
    )
    .unwrap();
    assert!(t3_after_dry["providerInstances"]["jcode"].is_object());

    // uninstall --purge removes jcode wiring & config, preserves antigravity_oauth.json
    let un_purge = Command::new(bin_exe())
        .args(["uninstall", "--purge"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(un_purge.status.success());

    let t3_after_purge: Value = serde_json::from_str(
        &fs::read_to_string(t3_dir.join("userdata").join("settings.json")).unwrap(),
    )
    .unwrap();
    assert!(t3_after_purge["providerInstances"]["jcode"].is_null());
    assert!(t3_after_purge["providerInstances"]["antigravity"].is_object());
    assert!(jcode_dir.join("antigravity_oauth.json").exists());
    assert!(!jcode_dir.join("acp-config.json").exists());

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn update_checks_and_installs_from_mock_github_release_archive() {
    assert_eq!(compare_semver("0.1.0", "0.2.0"), std::cmp::Ordering::Less);
    assert_eq!(
        compare_semver("0.2.0", "0.2.0-beta.1"),
        std::cmp::Ordering::Greater
    );

    let tmp = make_temp_dir("t3j-update-mock");
    let target_bin = tmp.join(if cfg!(windows) {
        "t3code-jcode-acp.exe"
    } else {
        "t3code-jcode-acp"
    });
    fs::write(&target_bin, b"old-binary").unwrap();

    // Package the REAL compiled binary into an archive so `--no-setup` updates & works cleanly
    let real_bin_bytes = fs::read(bin_exe()).unwrap();
    let triple = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else {
        "x86_64-apple-darwin"
    };

    let (asset_name, archive_bytes) = if cfg!(windows) {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file(
                format!("t3code-jcode-acp-{triple}/t3code-jcode-acp.exe"),
                options,
            )
            .unwrap();
            zw.write_all(&real_bin_bytes).unwrap();
            zw.finish().unwrap();
        }
        (
            format!("t3code-jcode-acp-{triple}.zip"),
            cursor.into_inner(),
        )
    } else {
        let mut tar_buf = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut tar_buf, flate2::Compression::fast());
            let mut tb = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(real_bin_bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tb.append_data(
                &mut header,
                format!("t3code-jcode-acp-{triple}/t3code-jcode-acp"),
                Cursor::new(&real_bin_bytes),
            )
            .unwrap();
            tb.into_inner().unwrap().finish().unwrap();
        }
        (format!("t3code-jcode-acp-{triple}.tar.gz"), tar_buf)
    };

    let mut hasher = Sha256::new();
    hasher.update(&archive_bytes);
    let digest = hasher.finalize();
    let mut sha_hex = String::new();
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut sha_hex, "{b:02x}");
    }
    let sha_text = format!("{sha_hex}  {asset_name}\n");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let base_clone = base_url.clone();
    let asset_clone = asset_name.clone();
    let archive_clone = archive_bytes.clone();
    let sha_clone = sha_text.clone();

    let server_handle = std::thread::spawn(move || {
        // Serve 4 requests: --check release JSON, update release JSON, archive download, sha256 download
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = [0u8; 4096];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&req_buf[..n]);
            let req_line = req_str.lines().next().unwrap_or("");
            if req_line.contains("/releases/latest") {
                let body = serde_json::to_string(&json!({
                    "tag_name": "v9.9.9",
                    "assets": [
                        {
                            "name": asset_clone,
                            "browser_download_url": format!("{base_clone}/download/{asset_clone}")
                        },
                        {
                            "name": format!("{asset_clone}.sha256"),
                            "browser_download_url": format!("{base_clone}/download/{asset_clone}.sha256")
                        }
                    ]
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if req_line.contains(".sha256") {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sha_clone.len(),
                    sha_clone
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if req_line.contains("/download/") {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    archive_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&archive_clone);
            }
            let _ = stream.flush();
        }
    });

    let chk = Command::new(bin_exe())
        .args(["update", "--check"])
        .env(
            "T3CODE_JCODE_RELEASE_API_URL",
            format!("{base_url}/releases"),
        )
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "{}",
        String::from_utf8_lossy(&chk.stderr)
    );
    let chk_out = String::from_utf8_lossy(&chk.stdout);
    assert!(chk_out.contains("Update available"));
    assert!(chk_out.contains("v9.9.9"));

    let upd = Command::new(bin_exe())
        .args(["update", "--no-setup"])
        .env(
            "T3CODE_JCODE_RELEASE_API_URL",
            format!("{base_url}/releases"),
        )
        .env("T3CODE_JCODE_UPDATE_TARGET", &target_bin)
        .output()
        .unwrap();
    assert!(
        upd.status.success(),
        "{}",
        String::from_utf8_lossy(&upd.stderr)
    );
    assert_eq!(fs::read(&target_bin).unwrap().len(), real_bin_bytes.len());

    let _ = server_handle.join();
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn detect_install_method_identifies_all_package_managers_and_standalone() {
    let npm_npmjs = detect_install_method(
        Path::new(
            "/usr/local/lib/node_modules/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp",
        ),
        None,
        None,
    );
    assert_eq!(
        npm_npmjs,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Npm,
            package_name: "t3code-jcode-acp".to_string(),
            registry: JsRegistry::Npmjs,
        }
    );

    let npm_gh = detect_install_method(
        Path::new(
            "C:/Users/user/AppData/Roaming/npm/node_modules/@faelayis/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp.exe",
        ),
        None,
        None,
    );
    assert_eq!(
        npm_gh,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Npm,
            package_name: "@faelayis/t3code-jcode-acp".to_string(),
            registry: JsRegistry::GitHubPackages,
        }
    );

    let bun = detect_install_method(
        Path::new(
            "/home/user/.bun/install/global/node_modules/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp",
        ),
        None,
        None,
    );
    assert_eq!(
        bun,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Bun,
            package_name: "t3code-jcode-acp".to_string(),
            registry: JsRegistry::Npmjs,
        }
    );

    let pnpm_npmjs = detect_install_method(
        Path::new(
            "/home/user/.local/share/pnpm/global/5/.pnpm/t3code-jcode-acp@0.1.2/node_modules/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp",
        ),
        None,
        None,
    );
    assert_eq!(
        pnpm_npmjs,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Pnpm,
            package_name: "t3code-jcode-acp".to_string(),
            registry: JsRegistry::Npmjs,
        }
    );

    let pnpm_gh = detect_install_method(
        Path::new(
            "/home/user/.local/share/pnpm/global/5/.pnpm/@faelayis+t3code-jcode-acp@0.1.2/node_modules/@faelayis/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp",
        ),
        None,
        None,
    );
    assert_eq!(
        pnpm_gh,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Pnpm,
            package_name: "@faelayis/t3code-jcode-acp".to_string(),
            registry: JsRegistry::GitHubPackages,
        }
    );

    let yarn_unix = detect_install_method(
        Path::new(
            "/home/user/.config/yarn/global/node_modules/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp",
        ),
        None,
        None,
    );
    assert_eq!(
        yarn_unix,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Yarn,
            package_name: "t3code-jcode-acp".to_string(),
            registry: JsRegistry::Npmjs,
        }
    );

    let yarn_win = detect_install_method(
        Path::new(
            "C:/Users/user/AppData/Local/Yarn/Data/global/node_modules/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp.exe",
        ),
        None,
        None,
    );
    assert_eq!(yarn_win, yarn_unix);

    let volta = detect_install_method(
        Path::new(
            "/home/user/.volta/tools/image/packages/t3code-jcode-acp/lib/node_modules/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp",
        ),
        None,
        None,
    );
    assert_eq!(
        volta,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Volta,
            package_name: "t3code-jcode-acp".to_string(),
            registry: JsRegistry::Npmjs,
        }
    );

    let mise = detect_install_method(
        Path::new(
            "/home/user/.local/share/mise/installs/npm-t3code-jcode-acp/0.1.2/lib/node_modules/t3code-jcode-acp/node_modules/.bin_real/t3code-jcode-acp",
        ),
        None,
        None,
    );
    assert_eq!(
        mise,
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Mise,
            package_name: "t3code-jcode-acp".to_string(),
            registry: JsRegistry::Npmjs,
        }
    );

    let tmp = make_temp_dir("t3j-detect-pm");

    // package.json identity detection
    let pkg_root = tmp
        .join("custom_prefix")
        .join("node_modules")
        .join("wrapper");
    let pkg_bin_dir = pkg_root.join("node_modules").join(".bin_real");
    fs::create_dir_all(&pkg_bin_dir).unwrap();
    fs::write(
        pkg_root.join("package.json"),
        r#"{"name":"@faelayis/t3code-jcode-acp"}"#,
    )
    .unwrap();
    let pkg_exe = pkg_bin_dir.join("t3code-jcode-acp.exe");
    assert_eq!(
        detect_install_method(&pkg_exe, None, None),
        InstallMethod::JsPackageManager {
            manager: JsPackageManager::Npm,
            package_name: "@faelayis/t3code-jcode-acp".to_string(),
            registry: JsRegistry::GitHubPackages,
        }
    );

    // Cargo vs Standalone with receipt override
    let cargo_home = tmp.join("cargo_home");
    let cargo_bin = cargo_home.join("bin");
    fs::create_dir_all(&cargo_bin).unwrap();
    let cargo_exe = cargo_bin.join("t3code-jcode-acp");
    assert_eq!(
        detect_install_method(&cargo_exe, Some(&cargo_home), None),
        InstallMethod::Standalone
    );

    fs::write(
        cargo_home.join(".crates2.json"),
        r#"{"installs":{"t3code-jcode-acp 0.1.2 (git+https://github.com/Faelayis/t3code-jcode-acp)":{}}}"#,
    )
    .unwrap();
    assert_eq!(
        detect_install_method(&cargo_exe, Some(&cargo_home), None),
        InstallMethod::Cargo
    );

    let receipt = tmp.join("t3code-jcode-acp-receipt.json");
    fs::write(&receipt, "{}").unwrap();
    assert_eq!(
        detect_install_method(&cargo_exe, Some(&cargo_home), Some(&receipt)),
        InstallMethod::Standalone
    );

    // Upgrade command formatting
    assert!(
        InstallMethod::Standalone
            .upgrade_commands(None, false)
            .is_empty()
    );
    assert_eq!(
        InstallMethod::Cargo.upgrade_commands(None, false),
        vec![
            "cargo install --git https://github.com/Faelayis/t3code-jcode-acp.git --force",
            "t3code-jcode-acp install",
        ]
    );
    assert_eq!(
        InstallMethod::Cargo.upgrade_commands(Some("v0.2.0"), true),
        vec![
            "cargo install --git https://github.com/Faelayis/t3code-jcode-acp.git --tag v0.2.0 --force"
        ]
    );
    assert_eq!(
        npm_gh.upgrade_commands(Some("0.2.0"), false),
        vec![
            "npm install -g @faelayis/t3code-jcode-acp@0.2.0 --registry=https://npm.pkg.github.com",
            "t3code-jcode-acp install",
        ]
    );
    assert_eq!(
        bun.upgrade_commands(None, true),
        vec!["bun add -g t3code-jcode-acp@latest"]
    );
    assert_eq!(
        pnpm_gh.upgrade_commands(None, false),
        vec![
            "pnpm add -g @faelayis/t3code-jcode-acp@latest --registry=https://npm.pkg.github.com",
            "t3code-jcode-acp install",
        ]
    );
    assert_eq!(
        yarn_unix.upgrade_commands(Some("0.2.0"), true),
        vec!["yarn global add t3code-jcode-acp@0.2.0"]
    );
    assert_eq!(
        volta.upgrade_commands(None, true),
        vec!["volta install t3code-jcode-acp@latest"]
    );
    assert_eq!(
        mise.upgrade_commands(Some("0.2.0"), false),
        vec![
            "mise use -g npm:t3code-jcode-acp@0.2.0",
            "t3code-jcode-acp install",
        ]
    );

    assert!(
        parse_update_args(&["--self".to_string()])
            .unwrap()
            .self_update
    );
    assert!(
        parse_update_args(&["--force-binary".to_string()])
            .unwrap()
            .self_update
    );
    assert!(
        parse_update_args(&["--beta".to_string()])
            .unwrap()
            .prerelease
    );
    assert!(
        parse_update_args(&["--pre".to_string()])
            .unwrap()
            .prerelease
    );
    assert!(
        parse_update_args(&["--prerelease".to_string()])
            .unwrap()
            .prerelease
    );

    // Numeric prerelease ordering (SemVer 2.0.0)
    assert_eq!(
        compare_semver("0.2.0-beta.10", "0.2.0-beta.2"),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        compare_semver("0.2.0-beta", "0.2.0-beta.1"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_semver("0.2.0", "0.2.0-beta.10"),
        std::cmp::Ordering::Greater
    );

    // select_latest_release ignores drafts and selects the highest SemVer tag
    let picked = select_latest_release(vec![
        GitHubRelease {
            tag_name: "v9.9.9-beta.1".to_string(),
            draft: true,
            prerelease: true,
            assets: vec![],
        },
        GitHubRelease {
            tag_name: "v0.3.2-beta.2".to_string(),
            draft: false,
            prerelease: true,
            assets: vec![],
        },
        GitHubRelease {
            tag_name: "v0.3.2-beta.10".to_string(),
            draft: false,
            prerelease: true,
            assets: vec![],
        },
        GitHubRelease {
            tag_name: "v0.3.1".to_string(),
            draft: false,
            prerelease: false,
            assets: vec![],
        },
    ])
    .unwrap();
    assert_eq!(picked.tag_name, "v0.3.2-beta.10");

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn update_beta_checks_prerelease_list_and_skips_drafts() {
    let triple = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else {
        "x86_64-apple-darwin"
    };
    let asset_ext = if cfg!(windows) { ".zip" } else { ".tar.gz" };
    let asset_name = format!("t3code-jcode-acp-{triple}{asset_ext}");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let base_clone = base_url.clone();
    let asset_clone = asset_name.clone();

    let server_handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut req_buf = [0u8; 4096];
        let n = stream.read(&mut req_buf).unwrap_or(0);
        let req_str = String::from_utf8_lossy(&req_buf[..n]);
        let req_line = req_str.lines().next().unwrap_or("");
        assert!(
            req_line.contains("/releases?per_page=30"),
            "expected prerelease list endpoint, got: {req_line}"
        );
        let body = serde_json::to_string(&json!([
            {
                "tag_name": "v9.9.9-beta.99",
                "draft": true,
                "prerelease": true,
                "assets": [
                    {
                        "name": asset_clone,
                        "browser_download_url": format!("{base_clone}/download/draft-{asset_clone}")
                    }
                ]
            },
            {
                "tag_name": "v9.9.0-beta.2",
                "draft": false,
                "prerelease": true,
                "assets": [
                    {
                        "name": asset_clone,
                        "browser_download_url": format!("{base_clone}/download/{asset_clone}")
                    }
                ]
            },
            {
                "tag_name": "v9.8.0",
                "draft": false,
                "prerelease": false,
                "assets": [
                    {
                        "name": asset_clone,
                        "browser_download_url": format!("{base_clone}/download/stable-{asset_clone}")
                    }
                ]
            }
        ]))
        .unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    });

    let chk = Command::new(bin_exe())
        .args(["update", "--check", "--beta"])
        .env(
            "T3CODE_JCODE_RELEASE_API_URL",
            format!("{base_url}/releases"),
        )
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "{}",
        String::from_utf8_lossy(&chk.stderr)
    );
    let chk_out = String::from_utf8_lossy(&chk.stdout);
    assert!(chk_out.contains("v9.9.0-beta.2 (prerelease)"), "{chk_out}");
    assert!(chk_out.contains("Update available"), "{chk_out}");

    let _ = server_handle.join();
}

#[test]
fn update_skips_binary_overwrite_for_package_manager_unless_self_flag() {
    let tmp = make_temp_dir("t3j-update-pm-guard");
    let pkg_dir = tmp
        .join(".bun")
        .join("install")
        .join("global")
        .join("node_modules")
        .join("t3code-jcode-acp");
    let bin_dir = pkg_dir.join("node_modules").join(".bin_real");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(
        pkg_dir.join("package.json"),
        r#"{"name":"t3code-jcode-acp"}"#,
    )
    .unwrap();

    let target_bin = bin_dir.join(if cfg!(windows) {
        "t3code-jcode-acp.exe"
    } else {
        "t3code-jcode-acp"
    });
    fs::write(&target_bin, b"old-binary").unwrap();

    let real_bin_bytes = fs::read(bin_exe()).unwrap();
    let triple = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else {
        "x86_64-apple-darwin"
    };

    let (asset_name, archive_bytes) = if cfg!(windows) {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file(
                format!("t3code-jcode-acp-{triple}/t3code-jcode-acp.exe"),
                options,
            )
            .unwrap();
            zw.write_all(&real_bin_bytes).unwrap();
            zw.finish().unwrap();
        }
        (
            format!("t3code-jcode-acp-{triple}.zip"),
            cursor.into_inner(),
        )
    } else {
        let mut tar_buf = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut tar_buf, flate2::Compression::fast());
            let mut tb = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(real_bin_bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tb.append_data(
                &mut header,
                format!("t3code-jcode-acp-{triple}/t3code-jcode-acp"),
                Cursor::new(&real_bin_bytes),
            )
            .unwrap();
            tb.into_inner().unwrap().finish().unwrap();
        }
        (format!("t3code-jcode-acp-{triple}.tar.gz"), tar_buf)
    };

    let mut hasher = Sha256::new();
    hasher.update(&archive_bytes);
    let digest = hasher.finalize();
    let mut sha_hex = String::new();
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut sha_hex, "{b:02x}");
    }
    let sha_text = format!("{sha_hex}  {asset_name}\n");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let base_clone = base_url.clone();
    let asset_clone = asset_name.clone();
    let archive_clone = archive_bytes.clone();
    let sha_clone = sha_text.clone();

    let server_handle = std::thread::spawn(move || {
        // Serve 5 requests: --check JSON, update JSON, --self JSON, archive, sha256
        for _ in 0..5 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = [0u8; 4096];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&req_buf[..n]);
            let req_line = req_str.lines().next().unwrap_or("");
            if req_line.contains("/releases/latest") {
                let body = serde_json::to_string(&json!({
                    "tag_name": "v9.9.9",
                    "assets": [
                        {
                            "name": asset_clone,
                            "browser_download_url": format!("{base_clone}/download/{asset_clone}")
                        },
                        {
                            "name": format!("{asset_clone}.sha256"),
                            "browser_download_url": format!("{base_clone}/download/{asset_clone}.sha256")
                        }
                    ]
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if req_line.contains(".sha256") {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sha_clone.len(),
                    sha_clone
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if req_line.contains("/download/") {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    archive_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&archive_clone);
            }
            let _ = stream.flush();
        }
    });

    let chk = Command::new(bin_exe())
        .args(["update", "--check"])
        .env(
            "T3CODE_JCODE_RELEASE_API_URL",
            format!("{base_url}/releases"),
        )
        .env("T3CODE_JCODE_UPDATE_TARGET", &target_bin)
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "{}",
        String::from_utf8_lossy(&chk.stderr)
    );
    let chk_out = String::from_utf8_lossy(&chk.stdout);
    assert!(chk_out.contains("bun (t3code-jcode-acp)"));
    assert!(chk_out.contains("bun add -g t3code-jcode-acp@latest"));

    let blocked = Command::new(bin_exe())
        .args(["update", "--no-setup"])
        .env(
            "T3CODE_JCODE_RELEASE_API_URL",
            format!("{base_url}/releases"),
        )
        .env("T3CODE_JCODE_UPDATE_TARGET", &target_bin)
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    let blocked_err = String::from_utf8_lossy(&blocked.stderr);
    assert!(blocked_err.contains("managed by bun (t3code-jcode-acp)"));
    assert!(blocked_err.contains("bun add -g t3code-jcode-acp@latest"));
    assert!(blocked_err.contains("--self"));
    assert_eq!(fs::read(&target_bin).unwrap(), b"old-binary");

    let forced = Command::new(bin_exe())
        .args(["update", "--self", "--no-setup"])
        .env(
            "T3CODE_JCODE_RELEASE_API_URL",
            format!("{base_url}/releases"),
        )
        .env("T3CODE_JCODE_UPDATE_TARGET", &target_bin)
        .output()
        .unwrap();
    assert!(
        forced.status.success(),
        "{}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert_eq!(fs::read(&target_bin).unwrap().len(), real_bin_bytes.len());

    let _ = server_handle.join();
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn install_preserves_jsonc_custom_fields_sets_timeout_and_aborts_on_corrupt_settings() {
    let tmp = make_temp_dir("t3j-install-jsonc");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&home).unwrap();

    let settings_path = t3_dir.join("userdata").join("settings.json");
    fs::write(
        &settings_path,
        r##"{
            // User JSONC comment
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "enabled": true, },
                /* Existing jcode customizations must be preserved */
                "jcode": {
                    "driver": "acpRegistry",
                    "accentColor": "#ffaa00",
                    "customModels": ["my-model"],
                    "authMethodId": "oauth-ag",
                    "config": { "source": "local", },
                },
            },
        }"##,
    )
    .unwrap();
    let mcp_path = jcode_dir.join("mcp.json");
    fs::write(
        &mcp_path,
        r#"{
            /* existing MCP servers */
            "servers": {
                "chrome-use": { "command": "chrome-use", "args": ["mcp",], },
            },
        }"#,
    )
    .unwrap();

    let inst = Command::new(bin_exe())
        .args(["install", "--no-models-dev", "--use-binary-path"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(
        inst.status.success(),
        "{}",
        String::from_utf8_lossy(&inst.stderr)
    );

    let settings_val: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        settings_val["providerInstances"]["jcode"]["accentColor"],
        "#ffaa00"
    );
    assert_eq!(
        settings_val["providerInstances"]["jcode"]["customModels"],
        json!(["my-model"])
    );
    assert_eq!(
        settings_val["providerInstances"]["jcode"]["authMethodId"],
        "oauth-ag"
    );
    assert_eq!(
        settings_val["providerInstances"]["jcode"]["driver"],
        "acpRegistry"
    );
    assert_eq!(
        settings_val["providerInstances"]["jcode"]["config"]["source"],
        "local"
    );
    assert_eq!(
        settings_val["providerInstances"]["antigravity"]["enabled"],
        true
    );

    let mcp_val: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert!(mcp_val["servers"]["chrome-use"].is_object());
    assert_eq!(mcp_val["servers"]["t3-code"]["timeout_secs"], 600);

    // Corrupt settings.json must abort non-zero without overwriting the file
    let corrupt_text = "{ corrupt json !!";
    fs::write(&settings_path, corrupt_text).unwrap();
    let fail = Command::new(bin_exe())
        .args(["install", "--no-models-dev", "--use-binary-path"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(!fail.status.success());
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), corrupt_text);

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn resolve_setup_commands_respects_windows_pathext_and_excludes_cargo_only_dir() {
    let tmp = make_temp_dir("t3j-resolve-pathext");
    let bin_dir = tmp.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    // Extensionless POSIX shim + .cmd in same Windows dir -> PATHEXT skips extensionless and hits .cmd
    fs::write(bin_dir.join("t3code-jcode-acp"), "#!/bin/sh\n").unwrap();
    let cmd_shim = bin_dir.join("t3code-jcode-acp.cmd");
    fs::write(&cmd_shim, "@echo off\r\n").unwrap();
    let win_env = CommandSearchEnv {
        path_env: bin_dir.to_string_lossy().into_owned(),
        ..CommandSearchEnv::default()
    };
    let res_cmd = resolve_setup_commands(&ResolveSetupCommandsParams {
        use_binary_path: false,
        search_env: &win_env,
        current_exe: "C:\\bin\\t3code-jcode-acp.exe",
        is_windows: true,
    });
    assert_eq!(res_cmd.mode, SetupCommandMode::BinaryFallbackCmd);

    // Binary ONLY inside ~/.cargo/bin (not on PATH) must NOT satisfy T3-visible BareBin
    let cargo_home = tmp.join("cargo");
    let cargo_bin = cargo_home.join("bin");
    fs::create_dir_all(&cargo_bin).unwrap();
    let cargo_exe = cargo_bin.join(if cfg!(windows) {
        "t3code-jcode-acp.exe"
    } else {
        "t3code-jcode-acp"
    });
    fs::write(&cargo_exe, "bin").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cargo_exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let isolated_env = CommandSearchEnv {
        path_env: tmp.join("empty-path").to_string_lossy().into_owned(),
        home_dir: Some(tmp.join("home").to_string_lossy().into_owned()),
        cargo_home: Some(cargo_home.to_string_lossy().into_owned()),
        ..CommandSearchEnv::default()
    };
    let res_cargo = resolve_setup_commands(&ResolveSetupCommandsParams {
        use_binary_path: false,
        search_env: &isolated_env,
        current_exe: &cargo_exe.to_string_lossy(),
        is_windows: cfg!(windows),
    });
    assert_eq!(res_cargo.mode, SetupCommandMode::BinaryFallbackMissing);

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn uninstall_dry_run_caches_and_project_overrides_cleanup() {
    let tmp = make_temp_dir("t3j-uninstall-caches");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&home).unwrap();

    let settings_path = t3_dir.join("userdata").join("settings.json");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&json!({
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "enabled": true },
                "jcode": { "driver": "acpRegistry", "enabled": true }
            },
            "projectSettingsOverrides": {
                "/proj/a": {
                    "providerInstances": {
                        "jcode": { "enabled": true },
                        "antigravity": { "enabled": true }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        jcode_dir.join("mcp.json"),
        serde_json::to_string_pretty(&json!({
            "servers": { "t3-code": { "command": "t3code-jcode-acp", "args": ["mcp-bridge"] } }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut paths = AppPaths::from_env();
    paths.home_dir = home.clone();
    paths.t3_dir = t3_dir.clone();
    paths.jcode_dir = jcode_dir.clone();
    paths.appdata = home.join("appdata");
    paths.local_appdata = home.join("localappdata");
    paths.agy_shim_path = jcode_dir.join("bin").join("agy-shim");

    let caches = model_cache_paths(&paths);
    for cache_path in &caches {
        if let Some(parent) = cache_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(cache_path, "{}").unwrap();
    }

    let dry = Command::new(bin_exe())
        .args(["uninstall", "--dry-run"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(dry.status.success());
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_out.contains("acp-model-options-"));
    assert!(dry_out.contains("acp-auth-"));
    for cache_path in &caches {
        assert!(
            dry_out.contains(cache_path.to_string_lossy().as_ref()),
            "missing {} in dry-run output:\n{dry_out}",
            cache_path.display()
        );
        assert!(cache_path.exists());
    }

    let real = Command::new(bin_exe())
        .arg("uninstall")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(real.status.success());
    for cache_path in &caches {
        assert!(!cache_path.exists());
    }

    let after: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert!(after["providerInstances"]["jcode"].is_null());
    assert!(after["providerInstances"]["antigravity"].is_object());
    assert!(after["projectSettingsOverrides"]["/proj/a"]["providerInstances"]["jcode"].is_null());
    assert!(
        after["projectSettingsOverrides"]["/proj/a"]["providerInstances"]["antigravity"]
            .is_object()
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn install_migrates_legacy_jcode_display_name_and_preserves_custom_name() {
    let tmp = make_temp_dir("t3j-display-name");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&home).unwrap();

    let settings_path = t3_dir.join("userdata").join("settings.json");

    // Prior default "J-Code" should migrate to "Jcode" on re-install.
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&json!({
            "providerInstances": {
                "jcode": {
                    "driver": "acpRegistry",
                    "displayName": "J-Code",
                    "enabled": true
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let migrate = Command::new(bin_exe())
        .args(["install", "--no-models-dev", "--use-binary-path"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(
        migrate.status.success(),
        "{}",
        String::from_utf8_lossy(&migrate.stderr)
    );
    let after_migrate: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        after_migrate["providerInstances"]["jcode"]["displayName"],
        "Jcode"
    );

    // Custom displayName must be preserved on re-install.
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&json!({
            "providerInstances": {
                "jcode": {
                    "driver": "acpRegistry",
                    "displayName": "My Custom Jcode",
                    "enabled": false
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let keep = Command::new(bin_exe())
        .args(["install", "--no-models-dev", "--use-binary-path"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(
        keep.status.success(),
        "{}",
        String::from_utf8_lossy(&keep.stderr)
    );
    let after_keep: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        after_keep["providerInstances"]["jcode"]["displayName"],
        "My Custom Jcode"
    );
    assert_eq!(after_keep["providerInstances"]["jcode"]["enabled"], false);

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn experiment_autorestart_flag_resolution() {
    use t3code_jcode_acp::core::config::{AcpConfig, resolve_effective_experiments};

    let cfg = AcpConfig::default();

    // Standalone `--experiment=autorestart` enables all features + auto_patch + auto_restart.
    let solo = resolve_effective_experiments(&cfg, Some("autorestart"));
    assert!(solo.auto_restart);
    assert!(solo.auto_patch);
    assert!(solo.all_features_enabled());

    // Selective `--experiment=subagents,autorestart` keeps only subagents + auto_patch + auto_restart.
    let selective = resolve_effective_experiments(&cfg, Some("subagents,autorestart"));
    assert!(selective.auto_restart);
    assert!(selective.auto_patch);
    assert!(selective.subagents);
    assert!(!selective.sub_providers);

    // Plain `--experiment` (`all`) keeps auto_restart off (Option A Ask UI preserved).
    let plain = resolve_effective_experiments(&cfg, Some("all"));
    assert!(!plain.auto_restart);
    assert!(plain.auto_patch);
    assert!(plain.all_features_enabled());
}

#[test]
fn autopatch_restart_slot_prevents_loops_and_allows_new_build() {
    use t3code_jcode_acp::commands::experiments::claim_autopatch_restart_slot;

    let tmp = std::env::temp_dir().join(format!("t3jcode-slot-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let target = tmp.join("server.asar");
    fs::write(&target, b"v1-unpatched").unwrap();
    let caps = ["limits", "mcp", "quota", "subagents", "subproviders"];

    // First attempt claims the slot.
    assert!(claim_autopatch_restart_slot(&tmp, &target, &caps, 1_000));
    // Repeat for the same build (even after cooldown) is blocked.
    assert!(!claim_autopatch_restart_slot(&tmp, &target, &caps, 1_005));
    assert!(!claim_autopatch_restart_slot(&tmp, &target, &caps, 2_000));

    // New build within 30s cooldown is still blocked (prevents concurrent/double restart).
    fs::write(&target, b"v2-updated-larger-payload").unwrap();
    assert!(!claim_autopatch_restart_slot(&tmp, &target, &caps, 1_010));

    // New build after 30s cooldown claims a fresh slot.
    assert!(claim_autopatch_restart_slot(&tmp, &target, &caps, 1_060));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn format_windows_shell_args_quotes_spaces_and_quotes() {
    use t3code_jcode_acp::commands::experiments::format_windows_shell_args;

    let args = vec![
        "experiments".to_string(),
        "restart".to_string(),
        "--apply".to_string(),
        "--t3-resources-dir".to_string(),
        r"C:\Program Files\T3 Code (Nightly)\resources\".to_string(),
        "say \"hi\"".to_string(),
        "".to_string(),
    ];
    assert_eq!(
        format_windows_shell_args(&args),
        r#"experiments restart --apply --t3-resources-dir "C:\Program Files\T3 Code (Nightly)\resources\\" "say \"hi\"" """#
    );
}
