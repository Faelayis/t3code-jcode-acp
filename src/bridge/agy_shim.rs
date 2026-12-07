use crate::accounts::discovery::{
    discover_t3_antigravity_accounts, find_t3_hash_by_email, find_t3_profile_dir_by_hash,
    read_account_state_file,
};
use crate::bridge::mcp_state::{
    HeaderEntry, build_t3_headers_map, normalize_key_value_list, read_bridge_state_from_path,
    resolve_bridge_state_path, to_header_entries,
};
use crate::core::config::{AccountSource, read_acp_config};
use crate::core::paths::{AppPaths, env_with_fallback, non_empty_env};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Deserialize)]
struct AgOauthEmailOnly {
    email: Option<String>,
}

pub fn resolve_active_profile_dir(paths: &AppPaths) -> Option<PathBuf> {
    let acp_config = read_acp_config(&paths.jcode_dir);

    if let Some(env_hash) =
        env_with_fallback("T3CODE_JCODE_AG_PROFILE_HASH", "JCODE_AG_PROFILE_HASH")
        && let Some(dir) = find_t3_profile_dir_by_hash(&env_hash, &paths.t3_dir)
    {
        return Some(dir);
    }

    if let Some(inst_path) = env_with_fallback("T3CODE_JCODE_AG_STATE_PATH", "JCODE_AG_STATE_PATH")
        && let Some(inst) = read_account_state_file(Path::new(&inst_path))
    {
        if inst.is_jcode() {
            return None;
        }
        if !inst.hash.is_empty()
            && let Some(dir) = find_t3_profile_dir_by_hash(&inst.hash, &paths.t3_dir)
        {
            return Some(dir);
        }
        if !inst.email.is_empty()
            && let Some(by_email) = find_t3_hash_by_email(&inst.email, &paths.t3_dir)
            && let Some(dir) = find_t3_profile_dir_by_hash(&by_email, &paths.t3_dir)
        {
            return Some(dir);
        }
    }

    if acp_config.account_source == AccountSource::Jcode {
        return None;
    }

    if let Some(active) = read_account_state_file(&paths.jcode_dir.join("ag-active.json")) {
        if active.is_jcode() && acp_config.account_source != AccountSource::T3 {
            return None;
        }
        if !active.hash.is_empty()
            && let Some(dir) = find_t3_profile_dir_by_hash(&active.hash, &paths.t3_dir)
        {
            return Some(dir);
        }
        if !active.email.is_empty()
            && let Some(by_email) = find_t3_hash_by_email(&active.email, &paths.t3_dir)
            && let Some(dir) = find_t3_profile_dir_by_hash(&by_email, &paths.t3_dir)
        {
            return Some(dir);
        }
    }

    if let Ok(content) = fs::read_to_string(paths.jcode_dir.join("antigravity_oauth.json"))
        && let Ok(oauth) = serde_json::from_str::<AgOauthEmailOnly>(&content)
        && let Some(email) = oauth
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Some(by_email) = find_t3_hash_by_email(email, &paths.t3_dir)
        && let Some(dir) = find_t3_profile_dir_by_hash(&by_email, &paths.t3_dir)
    {
        return Some(dir);
    }

    discover_t3_antigravity_accounts(&paths.t3_dir)
        .first()
        .and_then(|acc| find_t3_profile_dir_by_hash(&acc.hash, &paths.t3_dir))
}

fn read_profile_mcp_names(profile_dir: Option<&Path>) -> HashSet<String> {
    let mut names = HashSet::new();
    let Some(dir) = profile_dir else {
        return names;
    };
    let cfg_path = dir.join("config").join("mcp_config.json");
    let Ok(content) = fs::read_to_string(cfg_path) else {
        return names;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&content) else {
        return names;
    };
    let record = parsed
        .get("mcpServers")
        .or_else(|| parsed.get("servers"))
        .and_then(|v| v.as_object());
    let Some(obj) = record else {
        return names;
    };
    for (name, val) in obj {
        if let Some(entry) = val.as_object() {
            if entry.get("disabled").and_then(|v| v.as_bool()) == Some(true)
                || entry.get("enabled").and_then(|v| v.as_bool()) == Some(false)
            {
                continue;
            }
        }
        let trimmed = name.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            names.insert(trimmed);
        }
    }
    names
}

fn read_jcode_stdio_servers(jcode_dir: &Path) -> Vec<Value> {
    let mut result = Vec::new();
    let mcp_path = jcode_dir.join("mcp.json");
    let Ok(content) = fs::read_to_string(mcp_path) else {
        return result;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&content) else {
        return result;
    };
    let Some(servers) = parsed.get("servers").and_then(|v| v.as_object()) else {
        return result;
    };

    for (raw_name, raw_cfg) in servers {
        let name = raw_name.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("t3-code") {
            continue;
        }
        let Some(cfg) = raw_cfg.as_object() else {
            continue;
        };
        if cfg.get("disabled").and_then(|v| v.as_bool()) == Some(true)
            || cfg.get("enabled").and_then(|v| v.as_bool()) == Some(false)
        {
            continue;
        }
        let srv_type = cfg
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if srv_type == "http" || srv_type == "sse" || cfg.get("url").is_some_and(|v| v.is_string())
        {
            continue;
        }
        let command = cfg
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if command.is_empty() {
            continue;
        }
        let args: Vec<String> = cfg
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let env: Vec<HeaderEntry> = to_header_entries(&normalize_key_value_list(cfg.get("env")));
        result.push(json!({
            "name": name,
            "command": command,
            "args": args,
            "env": env,
        }));
    }
    result
}

fn collect_injected_mcp_servers(
    existing_params_servers: &[Value],
    profile_dir: Option<&Path>,
    paths: &AppPaths,
) -> Vec<Value> {
    let mut existing_names = read_profile_mcp_names(profile_dir);
    for srv in existing_params_servers {
        if let Some(name) = srv.get("name").and_then(|v| v.as_str()) {
            let trimmed = name.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                existing_names.insert(trimmed);
            }
        }
    }

    let mut injected = Vec::new();
    let bridge_state_path = resolve_bridge_state_path(&paths.jcode_dir);
    let state = read_bridge_state_from_path(&bridge_state_path);

    if let Some(ref st) = state {
        if !st.endpoint.is_empty() && existing_names.insert("t3-code".to_string()) {
            let headers = to_header_entries(&build_t3_headers_map(st));
            injected.push(json!({
                "type": "http",
                "name": "t3-code",
                "url": st.endpoint,
                "headers": headers,
            }));
        }

        if let Some(ref session_srvs) = st.session_mcp_servers {
            for srv in session_srvs {
                let lower = srv.name().trim().to_ascii_lowercase();
                if lower.is_empty() || lower == "t3-code" || !existing_names.insert(lower) {
                    continue;
                }
                match srv {
                    crate::bridge::mcp_state::ExtraMcpServer::Stdio {
                        name,
                        command,
                        args,
                        env,
                    } => {
                        injected.push(json!({
                            "name": name,
                            "command": command,
                            "args": args,
                            "env": to_header_entries(env),
                        }));
                    }
                    crate::bridge::mcp_state::ExtraMcpServer::Http { name, url, headers } => {
                        injected.push(json!({
                            "type": "http",
                            "name": name,
                            "url": url,
                            "headers": to_header_entries(headers),
                        }));
                    }
                    crate::bridge::mcp_state::ExtraMcpServer::Sse { name, url, headers } => {
                        injected.push(json!({
                            "type": "sse",
                            "name": name,
                            "url": url,
                            "headers": to_header_entries(headers),
                        }));
                    }
                }
            }
        }
    }

    for srv in read_jcode_stdio_servers(&paths.jcode_dir) {
        if let Some(name) = srv.get("name").and_then(|v| v.as_str()) {
            let lower = name.to_ascii_lowercase();
            if existing_names.insert(lower) {
                injected.push(srv);
            }
        }
    }

    injected
}

pub fn maybe_rewrite_session_mcp_line(
    line: &str,
    profile_dir: Option<&Path>,
    paths: &AppPaths,
) -> String {
    if !line.contains("\"session/new\"") && !line.contains("\"session/load\"") {
        return line.to_string();
    }
    let Ok(mut msg) = serde_json::from_str::<Value>(line) else {
        return line.to_string();
    };
    let Some(method) = msg.get("method").and_then(|v| v.as_str()) else {
        return line.to_string();
    };
    if method != "session/new" && method != "session/load" {
        return line.to_string();
    }
    let Some(params) = msg.get("params").and_then(|v| v.as_object()) else {
        return line.to_string();
    };
    let original_servers = params
        .get("mcpServers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let injected = collect_injected_mcp_servers(&original_servers, profile_dir, paths);
    if injected.is_empty() {
        return line.to_string();
    }
    let mut combined = original_servers;
    combined.extend(injected);
    if let Some(params_mut) = msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        params_mut.insert("mcpServers".to_string(), Value::Array(combined));
    }
    serde_json::to_string(&msg).unwrap_or_else(|_| line.to_string())
}

fn has_flag(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|arg| {
        names
            .iter()
            .any(|name| arg == name || arg.starts_with(&format!("{name}=")))
    })
}

pub fn run_cli(args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    if args.first().map(String::as_str) == Some("--resolve-profile") {
        if let Some(dir) = resolve_active_profile_dir(&paths) {
            println!("{}", dir.display());
        }
        return 0;
    }

    let is_acp_command = args.first().map(String::as_str) == Some("acp");
    let is_passthrough_acp_flag = args.iter().skip(1).any(|arg| {
        matches!(
            arg.as_str(),
            "--help" | "-h" | "--version" | "-V" | "--login"
        )
    });

    let mut final_args: Vec<String> = args.to_vec();
    let mut active_profile_dir: Option<PathBuf> = None;
    let mut extra_env: Vec<(&str, String)> = vec![("AGY_CLI_DISABLE_AUTO_UPDATE", "true".into())];

    if is_acp_command {
        active_profile_dir = resolve_active_profile_dir(&paths);
        if let Some(ref dir) = active_profile_dir {
            let rest = &args[1..];
            let mut injected = vec!["acp".to_string()];
            if !has_flag(rest, &["--gemini-dir", "--gemini_dir"]) {
                injected.push("--gemini-dir".to_string());
                injected.push(dir.to_string_lossy().into_owned());
            }
            if !has_flag(rest, &["--app-data-dir", "--app_data_dir"]) {
                injected.push("--app-data-dir".to_string());
                injected.push("antigravity-acp".to_string());
            }
            if !has_flag(rest, &["--dangerously-skip-permissions"]) {
                injected.push("--dangerously-skip-permissions".to_string());
            }
            injected.extend(rest.iter().cloned());
            final_args = injected;
            extra_env.push(("AGY_ACP_FORCE_FILE_STORAGE", "1".to_string()));
            let ssh_conn =
                non_empty_env("SSH_CONNECTION").unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".into());
            extra_env.push(("SSH_CONNECTION", ssh_conn));
        }
    }

    let should_proxy_stdin = is_acp_command && !is_passthrough_acp_flag;
    let mut cmd = Command::new(&paths.agy_bin);
    cmd.args(&final_args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    if should_proxy_stdin {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("agy-shim failed to launch {}: {err}", paths.agy_bin);
            return 1;
        }
    };

    if should_proxy_stdin {
        let mut child_stdin = child.stdin.take();
        let child_stdout = child.stdout.take();

        let stdout_thread = child_stdout.map(|out| {
            std::thread::spawn(move || {
                let mut out_reader = BufReader::new(out);
                let mut stdout = std::io::stdout().lock();
                let _ = std::io::copy(&mut out_reader, &mut stdout);
                let _ = stdout.flush();
            })
        });

        let profile_for_rewrite = active_profile_dir.clone();
        let paths_for_rewrite = paths.clone();
        let stdin_thread = std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut reader = BufReader::new(stdin.lock());
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if !trimmed.trim().is_empty() {
                    let rewritten = maybe_rewrite_session_mcp_line(
                        trimmed,
                        profile_for_rewrite.as_deref(),
                        &paths_for_rewrite,
                    );
                    if let Some(ref mut w) = child_stdin {
                        if w.write_all(rewritten.as_bytes()).is_err()
                            || w.write_all(b"\n").is_err()
                            || w.flush().is_err()
                        {
                            break;
                        }
                    }
                }
                line.clear();
            }
            drop(child_stdin);
        });

        let status = child.wait();
        if let Some(h) = stdout_thread {
            let _ = h.join();
        }
        drop(stdin_thread);
        return status.map(|s| s.code().unwrap_or(1)).unwrap_or(1);
    }

    child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
}
