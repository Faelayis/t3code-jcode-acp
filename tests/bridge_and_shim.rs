use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use t3code_jcode_acp::bridge::agy_shim::{
    maybe_extract_agy_elicitation_request,
    maybe_rewrite_initialize_capabilities_line_for_state_path,
};
use t3code_jcode_acp::bridge::elicitation::{
    ASK_QUESTION_TOOL_NAME, build_ask_question_elicitation_params,
    client_supports_form_elicitation, format_ask_question_tool_result,
    normalize_antigravity_elicitation_params,
};
use t3code_jcode_acp::core::paths::sha256_hex;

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

/// Creates a multi-call `agy-shim(.exe)` entrypoint pointing at the compiled test binary.
///
/// On Unix we use a symlink instead of `fs::copy` to avoid `ETXTBSY` ("Text file busy")
/// when parallel test threads fork while a newly copied executable's writable FD is open.
fn create_agy_shim_exe(dir: &std::path::Path) -> PathBuf {
    let shim_path = dir.join(if cfg!(windows) {
        "agy-shim.exe"
    } else {
        "agy-shim"
    });
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(bin_exe(), &shim_path).unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::copy(bin_exe(), &shim_path).unwrap();
    }
    shim_path
}

static MOCK_CLI_BUILT: OnceLock<String> = OnceLock::new();

fn mock_cli_exe() -> &'static str {
    MOCK_CLI_BUILT.get_or_init(|| {
        let exe = PathBuf::from(bin_exe());
        let parent = exe.parent().unwrap();
        let file_name = if cfg!(windows) {
            "mock_cli.exe"
        } else {
            "mock_cli"
        };
        let in_examples = parent.join("examples").join(file_name);
        let src_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join("mock_cli.rs");
        let src_mtime = fs::metadata(&src_path).and_then(|m| m.modified()).ok();
        let bin_mtime = fs::metadata(&in_examples).and_then(|m| m.modified()).ok();
        let needs_build = !in_examples.exists() || src_mtime > bin_mtime;
        if needs_build {
            let status = Command::new(env!("CARGO"))
                .args(["build", "--example", "mock_cli"])
                .status()
                .expect("failed to invoke cargo build --example mock_cli");
            assert!(status.success(), "cargo build --example mock_cli failed");
        }
        if in_examples.exists() {
            in_examples.to_string_lossy().into_owned()
        } else {
            parent.join(file_name).to_string_lossy().into_owned()
        }
    })
}

#[test]
fn switch_ag_blocks_best_and_lists_from_active_state() {
    let tmp = make_temp_dir("t3j-switch-ag");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let home = tmp.join("home");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(
        t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity"),
    )
    .unwrap();

    // `best` must exit 1 for ToS safety
    let best = Command::new(bin_exe())
        .args(["switch-ag", "best"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(!best.status.success());
    assert!(String::from_utf8_lossy(&best.stderr).contains("ToS compliance"));

    let hash = t3code_jcode_acp_sha256("antigravity");
    let prof = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(&hash)
        .join("antigravity-acp");
    fs::create_dir_all(&prof).unwrap();
    fs::write(
        prof.join("antigravity-oauth-token"),
        serde_json::to_string(&json!({
            "id_token_email": "alice@example.com",
            "token": { "access_token": "tok", "refresh_token": "ref", "expires_in": 3600 }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        jcode_dir.join("ag-active.json"),
        serde_json::to_string(&json!({
            "mode": "t3",
            "hash": hash,
            "alias": "alice",
            "email": "alice@example.com"
        }))
        .unwrap(),
    )
    .unwrap();

    let list = Command::new(bin_exe())
        .args(["switch-ag", "list"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let out = String::from_utf8_lossy(&list.stdout);
    assert!(out.contains("* [1] alice"));
    assert!(out.contains("alice@example.com"));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn agy_shim_multicall_injects_mcp_and_skips_gemini_dir_in_jcode_mode() {
    let tmp = make_temp_dir("t3j-agy-shim");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();

    let hash = t3code_jcode_acp_sha256("antigravity_2");
    let prof = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(&hash)
        .join("antigravity-acp");
    fs::create_dir_all(&prof).unwrap();
    fs::write(
        prof.join("antigravity-oauth-token"),
        serde_json::to_string(&json!({ "id_token_email": "bob@example.com", "token": {} }))
            .unwrap(),
    )
    .unwrap();

    fs::write(
        jcode_dir.join("mcp.json"),
        serde_json::to_string(&json!({
            "servers": {
                "t3-code": { "command": "t3code-jcode-acp", "args": ["mcp-bridge"] },
                "chrome-use": { "command": "chrome-use", "args": ["mcp"] }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bridge_state = tmp.join("bridge.json");
    fs::write(
        &bridge_state,
        serde_json::to_string(&json!({
            "endpoint": "http://127.0.0.1:4444/mcp",
            "authorization": "Bearer secret",
            "toolExposure": "full",
            "sessionMcpServers": [{
                "type": "http",
                "name": "extra-http",
                "url": "http://127.0.0.1:5555/mcp"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    // Symlink (Unix) / copy (Windows) compiled binary as agy-shim(.exe) to test argv[0] multi-call dispatch!
    let shim_copy = create_agy_shim_exe(&tmp);

    // Mode 1: --resolve-profile via argv[0]
    let resolved = Command::new(&shim_copy)
        .arg("--resolve-profile")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("AGY_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "agy")
        .output()
        .unwrap();
    assert!(resolved.status.success());
    assert!(String::from_utf8_lossy(&resolved.stdout).contains(&hash));

    // Mode 2: jcode account mode (via ag-state.json) skips --gemini-dir BUT still injects t3-code, sessionMcpServers, and jcode stdio servers!
    let ag_state = tmp.join("ag-state.json");
    fs::write(
        &ag_state,
        serde_json::to_string(
            &json!({ "mode": "jcode", "hash": "", "alias": "jcode", "email": "" }),
        )
        .unwrap(),
    )
    .unwrap();
    let log_file = tmp.join("agy.log");

    let mut child = Command::new(&shim_copy)
        .args(["acp"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_BRIDGE_STATE_PATH", &bridge_state)
        .env("T3CODE_JCODE_AG_STATE_PATH", &ag_state)
        .env("AGY_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "agy")
        .env("MOCK_LOG_PATH", &log_file)
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("JCODE_AG_STATE_PATH")
        .env_remove("JCODE_AG_PROFILE_HASH")
        .env_remove("T3CODE_JCODE_AG_PROFILE_HASH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session/new",
                "params": { "cwd": ".", "mcpServers": [] }
            })
        )
        .unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let resp: Value = serde_json::from_str(stdout_str.lines().next().unwrap()).unwrap();
    let echo_mcp = resp["result"]["echoMcp"].as_array().unwrap();
    let names: Vec<&str> = echo_mcp
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"t3-code"));
    assert!(names.contains(&"extra-http"));
    assert!(names.contains(&"chrome-use"));

    let log_text = fs::read_to_string(&log_file).unwrap();
    assert!(
        !log_text.contains("--gemini-dir"),
        "jcode mode must skip --gemini-dir"
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn mcp_bridge_inactive_and_multiplex_http_plus_stdio() {
    let tmp = make_temp_dir("t3j-mcp-bridge");
    let home = tmp.join("home");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();

    // 1. Inactive bridge returns -32001
    let missing_state = tmp.join("missing.json");
    let mut inactive = Command::new(bin_exe())
        .arg("mcp-bridge")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_BRIDGE_STATE_PATH", &missing_state)
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("MCP_BRIDGE_ENDPOINT")
        .env_remove("MCP_BRIDGE_HEADERS")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = inactive.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
        )
        .unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}}"
        )
        .unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\",\"params\":{{}}}}"
        )
        .unwrap();
    }
    drop(inactive.stdin.take());
    let out_inact = inactive.wait_with_output().unwrap();
    let lines: Vec<Value> = String::from_utf8_lossy(&out_inact.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let init_msg = lines.iter().find(|v| v["id"] == 1).expect("id 1 missing");
    let ping_msg = lines.iter().find(|v| v["id"] == 2).expect("id 2 missing");
    let list_msg = lines.iter().find(|v| v["id"] == 3).expect("id 3 missing");
    assert_eq!(init_msg["result"]["serverInfo"]["name"], "t3-code");
    assert_eq!(ping_msg["result"], json!({}));
    assert_eq!(list_msg["error"]["code"], -32001);

    // 2. Active bridge multiplexing Primary HTTP + Upstream Stdio MCP
    let captured_headers = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap_clone = Arc::clone(&captured_headers);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = format!("http://127.0.0.1:{port}/mcp");

    let srv_thread = std::thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            cap_clone.lock().unwrap().push(req.clone());

            let req_line = req.lines().next().unwrap_or("");
            if req_line.starts_with("GET ") {
                let resp = "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
                continue;
            }
            let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("");
            let rpc: Value = serde_json::from_str(body_part.trim()).unwrap_or(Value::Null);
            let id = rpc.get("id").cloned().unwrap_or(Value::Null);
            let method = rpc.get("method").and_then(|v| v.as_str()).unwrap_or("");

            let resp_body = if method == "initialize" {
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {} }
                    }
                }))
                .unwrap()
            } else if method == "tools/list" {
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [{ "name": "t3_hello", "description": "Hello from T3" }]
                    }
                }))
                .unwrap()
            } else {
                String::new()
            };

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nmcp-session-id: s-123\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let active_state = tmp.join("active-bridge.json");
    fs::write(
        &active_state,
        serde_json::to_string(&json!({
            "endpoint": endpoint,
            "authorization": "Bearer tok-abc",
            "toolExposure": "minimal",
            "jcodeExtraMcpServers": [{
                "type": "stdio",
                "name": "LocalTool",
                "command": mock_cli_exe(),
                "env": { "MOCK_CLI_MODE": "stdio_mcp" }
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let mut active = Command::new(bin_exe())
        .arg("mcp-bridge")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_BRIDGE_STATE_PATH", &active_state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = active.stdin.take().unwrap();
        let mut reader = BufReader::new(active.stdout.take().unwrap());

        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"initialize\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l1 = String::new();
        reader.read_line(&mut l1).unwrap();
        let v1: Value = serde_json::from_str(&l1).unwrap();
        assert_eq!(v1["id"], 10);

        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"tools/list\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l2 = String::new();
        reader.read_line(&mut l2).unwrap();
        let v2: Value = serde_json::from_str(&l2).unwrap();
        let tools = v2["result"]["tools"].as_array().unwrap();
        let tool_names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(tool_names.contains(&"t3_hello"));
        assert!(tool_names.contains(&"localtool__ping_tool"));

        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": { "name": "localtool__ping_tool", "arguments": {} }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l3 = String::new();
        reader.read_line(&mut l3).unwrap();
        let v3: Value = serde_json::from_str(&l3).unwrap();
        assert_eq!(v3["result"]["content"][0]["text"], "stdio:ping_tool");
    }

    let _ = active.wait();
    let _ = srv_thread.join();

    let hdrs_joined = captured_headers
        .lock()
        .unwrap()
        .join("\n")
        .to_ascii_lowercase();
    assert!(hdrs_joined.contains("authorization: bearer tok-abc"));
    assert!(hdrs_joined.contains("t3-tool-exposure: minimal"));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn agy_shim_flags_env_isolation_and_session_resume_fork_mcp() {
    let tmp = make_temp_dir("t3j-agy-shim-compat");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();

    let hash = t3code_jcode_acp_sha256("antigravity");
    let prof = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(&hash)
        .join("antigravity-acp");
    fs::create_dir_all(&prof).unwrap();
    fs::write(
        prof.join("antigravity-oauth-token"),
        serde_json::to_string(&json!({ "id_token_email": "alice@example.com", "token": {} }))
            .unwrap(),
    )
    .unwrap();

    fs::write(
        jcode_dir.join("mcp.json"),
        serde_json::to_string(&json!({
            "servers": {
                "t3-code": { "command": "t3code-jcode-acp", "args": ["mcp-bridge"] },
                "extra-stdio": { "command": "mock-stdio", "args": ["run"] }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bridge_state = tmp.join("bridge.json");
    fs::write(
        &bridge_state,
        serde_json::to_string(&json!({
            "endpoint": "http://127.0.0.1:4444/mcp",
            "authorization": "Bearer secret",
            "sessionMcpServers": [{
                "type": "http",
                "name": "extra-http",
                "url": "http://127.0.0.1:5555/mcp"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let t3_ag_state = tmp.join("ag-t3.json");
    fs::write(
        &t3_ag_state,
        serde_json::to_string(&json!({
            "mode": "t3",
            "hash": hash,
            "alias": "alice",
            "email": "alice@example.com"
        }))
        .unwrap(),
    )
    .unwrap();

    let shim_copy = create_agy_shim_exe(&tmp);

    // 1. acp --help and --version pass straight through without runtime flags
    for info_flag in ["--help", "--version"] {
        let log_file = tmp.join(format!("info-{}.log", info_flag.trim_start_matches('-')));
        let out = Command::new(&shim_copy)
            .args(["acp", info_flag])
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("T3CODE_HOME", &t3_dir)
            .env("T3_HOME", &t3_dir)
            .env("JCODE_HOME", &jcode_dir)
            .env("T3CODE_JCODE_AG_STATE_PATH", &t3_ag_state)
            .env("AGY_BIN", mock_cli_exe())
            .env("MOCK_CLI_MODE", "agy")
            .env("MOCK_LOG_PATH", &log_file)
            .output()
            .unwrap();
        assert!(out.status.success());
        let first_line = fs::read_to_string(&log_file)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string();
        let logged: Value = serde_json::from_str(&first_line).unwrap();
        let args = logged["args"].as_array().unwrap();
        assert_eq!(args, &vec![json!("acp"), json!(info_flag)]);
    }

    // 2. acp --login injects --gemini-dir/--app-data-dir without --dangerously-skip-permissions
    let login_log = tmp.join("login.log");
    let login_out = Command::new(&shim_copy)
        .args(["acp", "--login"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_AG_STATE_PATH", &t3_ag_state)
        .env("AGY_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "agy")
        .env("MOCK_LOG_PATH", &login_log)
        .output()
        .unwrap();
    assert!(login_out.status.success());
    let login_first: Value = serde_json::from_str(
        fs::read_to_string(&login_log)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let login_args: Vec<&str> = login_first["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(login_args.contains(&"--gemini-dir"));
    assert!(login_args.contains(&"--app-data-dir"));
    assert!(login_args.contains(&"--login"));
    assert!(!login_args.contains(&"--dangerously-skip-permissions"));

    // 3. T3 mode ACP: sets GEMINI_HOME + SSH_CONNECTION fallback, scrubs GEMINI_API_KEY,
    // and injects MCP on session/resume + session/fork
    let t3_log = tmp.join("t3-acp.log");
    let mut t3_child = Command::new(&shim_copy)
        .args(["acp"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_BRIDGE_STATE_PATH", &bridge_state)
        .env("T3CODE_JCODE_AG_STATE_PATH", &t3_ag_state)
        .env("AGY_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "agy")
        .env("MOCK_LOG_PATH", &t3_log)
        .env("GEMINI_API_KEY", "should-be-scrubbed")
        .env("T3CODE_THREAD_ID", "thread-unpatched")
        .env_remove("T3CODE_JCODE_PATCHED_CAPS")
        .env_remove("SSH_CONNECTION")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("JCODE_AG_STATE_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = t3_child.stdin.as_mut().unwrap();
        for (id, method) in [(1, "session/resume"), (2, "session/fork")] {
            writeln!(
                stdin,
                "{}",
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": { "sessionId": "s-1", "cwd": ".", "mcpServers": [] }
                })
            )
            .unwrap();
        }
    }
    drop(t3_child.stdin.take());
    let t3_out = t3_child.wait_with_output().unwrap();
    assert!(t3_out.status.success());
    let out_lines: Vec<Value> = String::from_utf8_lossy(&t3_out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(out_lines.len(), 2);
    for resp in &out_lines {
        let names: Vec<&str> = resp["result"]["echoMcp"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"t3-code"));
        assert!(names.contains(&"extra-http"));
        assert!(names.contains(&"extra-stdio"));
    }

    let t3_log_text = fs::read_to_string(&t3_log).unwrap();
    let env_line = t3_log_text
        .lines()
        .find(|l| l.contains("\"agy_env\""))
        .expect("missing agy_env log entry");
    let env_val: Value = serde_json::from_str(env_line).unwrap();
    let prof_root = prof.parent().unwrap();
    assert_eq!(
        env_val["agy_env"]["GEMINI_HOME"],
        prof_root.to_string_lossy().as_ref()
    );
    assert!(env_val["agy_env"]["GEMINI_API_KEY"].is_null());
    assert!(env_val["agy_env"]["T3CODE_THREAD_ID"].is_null());
    assert_eq!(
        env_val["agy_env"]["SSH_CONNECTION"],
        "127.0.0.1 0 127.0.0.1 0"
    );

    // 4. jcode mode also injects MCP on session/resume + session/fork while skipping --gemini-dir
    let jcode_ag_state = tmp.join("ag-jcode.json");
    fs::write(
        &jcode_ag_state,
        serde_json::to_string(
            &json!({ "mode": "jcode", "hash": "", "alias": "jcode", "email": "" }),
        )
        .unwrap(),
    )
    .unwrap();
    let jcode_log = tmp.join("jcode-acp.log");
    let mut jcode_child = Command::new(&shim_copy)
        .args(["acp"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_BRIDGE_STATE_PATH", &bridge_state)
        .env("T3CODE_JCODE_AG_STATE_PATH", &jcode_ag_state)
        .env("AGY_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "agy")
        .env("MOCK_LOG_PATH", &jcode_log)
        .env("T3CODE_THREAD_ID", "thread-patched")
        .env("T3CODE_JCODE_PATCHED_CAPS", "limits,portdiscovery")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("JCODE_AG_STATE_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = jcode_child.stdin.as_mut().unwrap();
        for (id, method) in [(1, "session/resume"), (2, "session/fork")] {
            writeln!(
                stdin,
                "{}",
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": { "sessionId": "s-1", "cwd": ".", "mcpServers": [] }
                })
            )
            .unwrap();
        }
    }
    drop(jcode_child.stdin.take());
    let jcode_out = jcode_child.wait_with_output().unwrap();
    assert!(jcode_out.status.success());
    for line in String::from_utf8_lossy(&jcode_out.stdout).lines() {
        let resp: Value = serde_json::from_str(line).unwrap();
        let names: Vec<&str> = resp["result"]["echoMcp"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"t3-code"));
        assert!(names.contains(&"extra-http"));
        assert!(names.contains(&"extra-stdio"));
    }
    let jcode_env_line = fs::read_to_string(&jcode_log)
        .unwrap()
        .lines()
        .find(|l| l.contains("\"agy_env\""))
        .expect("missing jcode agy_env log entry")
        .to_string();
    let jcode_env_val: Value = serde_json::from_str(&jcode_env_line).unwrap();
    assert_eq!(
        jcode_env_val["agy_env"]["T3CODE_THREAD_ID"],
        "thread-patched"
    );
    assert!(
        !fs::read_to_string(&jcode_log)
            .unwrap()
            .contains("--gemini-dir")
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn mcp_bridge_parse_error_2025_06_18_sse_cr_202_204_shutdown_and_delete() {
    let tmp = make_temp_dir("t3j-mcp-bridge-compat");
    let home = tmp.join("home");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();

    let captured_reqs = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap_clone = Arc::clone(&captured_reqs);
    let stop_srv = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop_srv);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = format!("http://127.0.0.1:{port}/mcp");

    let srv_thread = std::thread::spawn(move || {
        while !stop_clone.load(Ordering::Relaxed) {
            let mut stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            let _ = stream.set_nonblocking(false);
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            cap_clone.lock().unwrap().push(req.clone());

            let req_line = req.lines().next().unwrap_or("");
            if req_line.starts_with("GET ") {
                let resp = "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                continue;
            }
            if req_line.starts_with("DELETE ") {
                let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                break;
            }

            let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("");
            let rpc: Value = serde_json::from_str(body_part.trim()).unwrap_or(Value::Null);
            let id = rpc.get("id").cloned().unwrap_or(Value::Null);
            let method = rpc.get("method").and_then(|v| v.as_str()).unwrap_or("");

            match method {
                "initialize" => {
                    let body = serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": { "tools": {} }
                        }
                    }))
                    .unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nmcp-session-id: s-del-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                "notifications/initialized" => {
                    let resp =
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
                "tools/list" => {
                    let sse_payload = serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{ "name": "sse_cr_tool", "description": "CR SSE tool" }]
                        }
                    }))
                    .unwrap();
                    let sse_body = format!("event: message\rdata: {sse_payload}\r\r");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse_body.len(),
                        sse_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                "notifications/custom_204" => {
                    let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
                "prompts/list" => {
                    let body = serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "prompts": [] }
                    }))
                    .unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                _ => {
                    let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
            let _ = stream.flush();
        }
    });

    let active_state = tmp.join("active-bridge.json");
    fs::write(
        &active_state,
        serde_json::to_string(&json!({
            "endpoint": endpoint,
            "authorization": "Bearer tok-del"
        }))
        .unwrap(),
    )
    .unwrap();

    let mut active = Command::new(bin_exe())
        .arg("mcp-bridge")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_BRIDGE_STATE_PATH", &active_state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = active.stdin.take().unwrap();
        let mut reader = BufReader::new(active.stdout.take().unwrap());

        // 1. Invalid JSON -> -32700 Parse error, bridge remains alive
        writeln!(stdin, "{{not-valid-json").unwrap();
        stdin.flush().unwrap();
        let mut l_err = String::new();
        reader.read_line(&mut l_err).unwrap();
        let v_err: Value = serde_json::from_str(&l_err).unwrap();
        assert_eq!(v_err["error"]["code"], -32700);
        assert!(v_err["id"].is_null());

        // 2. initialize without protocolVersion -> defaults to 2025-06-18
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l1 = String::new();
        reader.read_line(&mut l1).unwrap();
        let v1: Value = serde_json::from_str(&l1).unwrap();
        assert_eq!(v1["result"]["protocolVersion"], "2025-06-18");

        // 3. shutdown notification + shutdown request handled locally (never HTTP POSTed)
        writeln!(stdin, "{{\"jsonrpc\":\"2.0\",\"method\":\"shutdown\"}}").unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"shutdown\"}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l2 = String::new();
        reader.read_line(&mut l2).unwrap();
        let v2: Value = serde_json::from_str(&l2).unwrap();
        assert_eq!(v2["id"], 2);
        assert_eq!(v2["result"], json!({}));

        // 4. tools/list via SSE with bare \r\r delimiter
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l3 = String::new();
        reader.read_line(&mut l3).unwrap();
        let v3: Value = serde_json::from_str(&l3).unwrap();
        assert_eq!(v3["result"]["tools"][0]["name"], "sse_cr_tool");

        // 5. Notification receiving HTTP 204 succeeds silently, followed by prompts/list
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/custom_204\"}}"
        )
        .unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"prompts/list\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l4 = String::new();
        reader.read_line(&mut l4).unwrap();
        let v4: Value = serde_json::from_str(&l4).unwrap();
        assert_eq!(v4["id"], 4);
        assert_eq!(v4["result"]["prompts"], json!([]));

        // 6. Pipelined initialize + ping: initialize settles and responds before ping
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"2025-06-18\"}}}}"
        )
        .unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"ping\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l5 = String::new();
        reader.read_line(&mut l5).unwrap();
        let v5: Value = serde_json::from_str(&l5).unwrap();
        assert_eq!(v5["id"], 5);
        let mut l6 = String::new();
        reader.read_line(&mut l6).unwrap();
        let v6: Value = serde_json::from_str(&l6).unwrap();
        assert_eq!(v6["id"], 6);
    }

    let status = active.wait().unwrap();
    assert!(status.success());
    stop_srv.store(true, Ordering::Relaxed);
    let _ = srv_thread.join();

    let reqs = captured_reqs.lock().unwrap();
    assert!(
        !reqs.iter().any(|r| r.contains("\"shutdown\"")),
        "shutdown must be handled locally without POSTing to primary"
    );
    let init_req = reqs
        .iter()
        .find(|r| r.contains("\"initialize\""))
        .expect("missing initialize POST");
    assert!(
        init_req
            .to_ascii_lowercase()
            .contains("mcp-protocol-version: 2025-06-18")
    );
    let del_req = reqs
        .iter()
        .find(|r| r.starts_with("DELETE "))
        .expect("missing HTTP DELETE on stdin close");
    let del_lower = del_req.to_ascii_lowercase();
    assert!(del_lower.contains("mcp-session-id: s-del-1"));
    assert!(del_lower.contains("mcp-protocol-version: 2025-06-18"));
    assert!(del_lower.contains("authorization: bearer tok-del"));

    let _ = fs::remove_dir_all(tmp);
}

fn t3code_jcode_acp_sha256(s: &str) -> String {
    sha256_hex(s.as_bytes())
}

#[test]
fn agy_shim_sideband_tap_parsing_and_event_extraction() {
    use std::collections::HashSet;
    use t3code_jcode_acp::bridge::agy_shim::{
        AgyEventTapEndpoint, extract_agy_tap_event, parse_agy_event_tap_env,
        track_inbound_prompt_request,
    };

    // Valid loopback TCP config
    let cfg = parse_agy_event_tap_env("127.0.0.1:41234:abc123").expect("valid loopback tap");
    assert!(matches!(cfg.endpoint, AgyEventTapEndpoint::Tcp(a) if a.port() == 41234));
    assert_eq!(cfg.token, "abc123");

    #[cfg(unix)]
    {
        let ucfg =
            parse_agy_event_tap_env("unix:/tmp/t3j-tap-test.sock:tok42").expect("valid unix tap");
        assert_eq!(
            ucfg.endpoint,
            AgyEventTapEndpoint::Unix(std::path::PathBuf::from("/tmp/t3j-tap-test.sock"))
        );
        assert_eq!(ucfg.token, "tok42");
        assert!(parse_agy_event_tap_env("unix::tok42").is_none());
    }

    // Reject non-loopback and missing token
    assert!(parse_agy_event_tap_env("192.168.1.50:41234:abc123").is_none());
    assert!(parse_agy_event_tap_env("127.0.0.1:41234:").is_none());
    assert!(parse_agy_event_tap_env("not-an-addr").is_none());

    let mut pending = HashSet::new();
    track_inbound_prompt_request(
        r#"{"jsonrpc":"2.0","id":7,"method":"session/prompt","params":{"sessionId":"ag-1","prompt":[]}}"#,
        &mut pending,
    );
    assert!(pending.contains("7"));

    // Taps thought chunks, tool calls, plans, and usage updates
    let thought = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"Analyzing..."}}}}"#,
        &mut pending,
    )
    .expect("should tap agent_thought_chunk");
    let thought_val: Value = serde_json::from_str(&thought).unwrap();
    assert_eq!(thought_val["kind"], "session_update");
    assert_eq!(
        thought_val["update"]["sessionUpdate"],
        "agent_thought_chunk"
    );

    let tool = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"tool_call","toolCallId":"tc-1","title":"Read file","status":"in_progress"}}}"#,
        &mut pending,
    )
    .expect("should tap tool_call");
    let tool_val: Value = serde_json::from_str(&tool).unwrap();
    assert_eq!(tool_val["update"]["toolCallId"], "tc-1");

    let usage = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"usage_update","used":42000,"size":1000000}}}"#,
        &mut pending,
    )
    .expect("should tap usage_update");
    let usage_val: Value = serde_json::from_str(&usage).unwrap();
    assert_eq!(usage_val["update"]["used"], 42000);

    // Denylist: future/unknown UI updates pass through automatically
    let custom = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"future_ui_event","detail":"ok"}}}"#,
        &mut pending,
    )
    .expect("denylist should forward future non-blocked sessionUpdate kinds");
    let custom_val: Value = serde_json::from_str(&custom).unwrap();
    assert_eq!(custom_val["update"]["sessionUpdate"], "future_ui_event");

    // Must exclude message deltas/replays and agy-owned session control updates
    for blocked in [
        "agent_message_chunk",
        "agent_message",
        "user_message_chunk",
        "user_message",
        "available_commands_update",
        "config_option_update",
        "current_mode_update",
        "session_info_update",
    ] {
        let line = format!(
            r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"ag-1","update":{{"sessionUpdate":"{blocked}"}}}}}}"#
        );
        assert!(
            extract_agy_tap_event(&line, &mut pending).is_none(),
            "should block {blocked}"
        );
    }

    // Taps result.usage from matching session/prompt response and clears pending ID
    let prompt_resp = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","id":7,"result":{"stopReason":"end_turn","usage":{"inputTokens":12400,"outputTokens":620,"cachedReadTokens":8000}}}"#,
        &mut pending,
    )
    .expect("should tap prompt result.usage");
    let resp_val: Value = serde_json::from_str(&prompt_resp).unwrap();
    assert_eq!(resp_val["kind"], "prompt_usage");
    assert_eq!(resp_val["usage"]["inputTokens"], 12400);
    assert!(!pending.contains("7"));

    // Normalizes Antigravity swarm tool call titles and reads on-disk members.json
    use t3code_jcode_acp::bridge::agy_shim::read_agy_swarm_roster_tap_event;
    let swarm_add = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"tool_call","toolCallId":"c1","title":"Run swarm","rawInput":{"action":"add","name":"tester"}}}}"#,
        &mut pending,
    )
    .expect("should tap swarm add tool_call");
    let swarm_add_val: Value = serde_json::from_str(&swarm_add).unwrap();
    assert_eq!(swarm_add_val["update"]["title"], "Add swarm worker @tester");

    let swarm_title = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"tool_call","toolCallId":"c2","title":"Run swarm","rawInput":{"action":"title","title":"Swarm Test"}}}}"#,
        &mut pending,
    )
    .expect("should tap swarm title tool_call");
    let swarm_title_val: Value = serde_json::from_str(&swarm_title).unwrap();
    assert_eq!(
        swarm_title_val["update"]["title"],
        "Set swarm title \"Swarm Test\""
    );

    let read_board = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"tool_call","toolCallId":"c3","title":"Run read_board","rawInput":{"since":2}}}}"#,
        &mut pending,
    )
    .expect("should tap read_board");
    let read_board_val: Value = serde_json::from_str(&read_board).unwrap();
    assert_eq!(read_board_val["update"]["title"], "Read swarm board");

    let post_msg = extract_agy_tap_event(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ag-1","update":{"sessionUpdate":"tool_call","toolCallId":"c4","title":"Run post_message","rawInput":{"text":"done"}}}}"#,
        &mut pending,
    )
    .expect("should tap post_message");
    let post_msg_val: Value = serde_json::from_str(&post_msg).unwrap();
    assert_eq!(post_msg_val["update"]["title"], "Post to swarm board");

    let tmp = make_temp_dir("t3j-agy-swarm-roster");
    let members_path = tmp
        .join("antigravity-acp")
        .join("brain")
        .join("sess-123")
        .join(".system_generated")
        .join("swarm")
        .join("members.json");
    fs::create_dir_all(members_path.parent().unwrap()).unwrap();
    fs::write(
        &members_path,
        r#"{"title":"Swarm Test","members":{"coordinator":{"role":"coordinator"},"tester":{"role":"worker","phase":"RUNNING","wake_mode":"mentions","killed":false}}}"#,
    )
    .unwrap();
    let roster_line =
        read_agy_swarm_roster_tap_event(&tmp, "sess-123").expect("should read valid members.json");
    let roster_val: Value = serde_json::from_str(&roster_line).unwrap();
    assert_eq!(roster_val["kind"], "agy_swarm_members");
    assert_eq!(roster_val["roster"]["title"], "Swarm Test");
    assert!(read_agy_swarm_roster_tap_event(&tmp, "../escape").is_none());
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn token_tracker_sideband_usage_and_context_fallback_footer() {
    use t3code_jcode_acp::acp::tokens::TokenTracker;

    let tmp = make_temp_dir("t3j-token-footer");
    let cfg_path = tmp.join("tokens-config.json");
    let mut tracker = TokenTracker::new(cfg_path);

    // Seed baseline usage_update before turn 1
    let (u0, _) = tracker.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": { "sessionUpdate": "usage_update", "used": 10000, "size": 1000000 }
        }
    }));
    assert_eq!(u0["params"]["update"]["used"], 10000);

    // Turn 1: jcode omits result.usage, but agy-shim sideband provided real prompt_usage
    tracker.record_prompt_start(&json!(1), "s1");
    let _ = tracker.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "t1",
                "title": "Read file",
                "status": "completed",
                "rawInput": { "path": "src/main.rs" }
            }
        }
    }));
    let _ = tracker.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": { "sessionUpdate": "usage_update", "used": 12500, "size": 1000000 }
        }
    }));
    tracker.record_sideband_prompt_usage(
        "s1",
        json!({ "inputTokens": 12400, "outputTokens": 620, "cachedReadTokens": 8000 }),
    );
    let (sid, footer) = tracker
        .handle_prompt_completion(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "stopReason": "end_turn" }
        }))
        .expect("should emit footer from sideband prompt_usage");
    assert_eq!(sid, "s1");
    assert_eq!(
        footer,
        "\n\n_13k/1.0m ctx (1%) · 20k in (39% cached) · 620 out · 1 tool_"
    );

    // KV cache miss + real compaction card (separate session so Turn 2/3 baselines stay intact)
    tracker.record_prompt_start(&json!(99), "s-kv");
    tracker.record_kv_cache_miss("s-kv", "prefix_changed");
    let compact_msg =
        tracker.emit_real_compaction("s-kv", "background", Some(120_000), Some(42_000));
    assert_eq!(
        compact_msg["params"]["update"]["sessionUpdate"],
        "compaction_update"
    );
    assert!(
        compact_msg["params"]["update"]["summary"][0]["text"]
            .as_str()
            .unwrap()
            .contains("120k tok → 42k tok")
    );
    let (_, miss_footer) = tracker
        .handle_prompt_completion(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "result": {
                "stopReason": "end_turn",
                "usage": { "inputTokens": 4000, "outputTokens": 200, "cachedReadTokens": 1000 }
            }
        }))
        .expect("should emit footer with cache miss warning");
    assert_eq!(
        miss_footer,
        "\n\n_42k ctx · 4.0k in (25% cached) · 200 out · ⚠ cache miss (prefix_changed)_"
    );

    // Turn 2: neither jcode nor agy-shim returned result.usage, only real usage_update
    tracker.record_prompt_start(&json!(2), "s1");
    let _ = tracker.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": { "sessionUpdate": "usage_update", "used": 15000, "size": 1000000 }
        }
    }));
    let (sid2, footer2) = tracker
        .handle_prompt_completion(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": { "stopReason": "end_turn" }
        }))
        .expect("should emit context fallback footer from real usage_update");
    assert_eq!(sid2, "s1");
    assert_eq!(footer2, "\n\n_15k/1.0m ctx (2%)_");

    // Turn 3 on fresh session with zero usage data returns None
    tracker.record_prompt_start(&json!(3), "s2");
    assert!(
        tracker
            .handle_prompt_completion(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "result": { "stopReason": "end_turn" }
            }))
            .is_none()
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn elicitation_schema_helpers_and_antigravity_normalization() {
    assert!(client_supports_form_elicitation(&json!({
        "clientCapabilities": { "elicitation": { "form": {} } }
    })));
    assert!(!client_supports_form_elicitation(&json!({
        "clientCapabilities": { "elicitation": { "url": {} } }
    })));
    assert!(!client_supports_form_elicitation(&json!({
        "clientCapabilities": { "elicitation": { "form": false } }
    })));
    assert!(!client_supports_form_elicitation(&json!({})));

    let (params, metas) = build_ask_question_elicitation_params(&json!({
        "message": "Confirm deployment settings",
        "questions": [
            {
                "id": "env",
                "header": "Target",
                "question": "Which environment?",
                "options": [
                    { "label": "Staging", "value": "staging", "description": "Safe test env" },
                    "production"
                ]
            },
            {
                "header": "Checks",
                "question": "Which checks should run?",
                "multi_select": true,
                "options": ["lint", "test"]
            },
            {
                "header": "Notes",
                "question": "Any release notes?",
                "required": false
            }
        ]
    }))
    .unwrap();

    assert_eq!(params["mode"], "form");
    assert_eq!(params["message"], "Confirm deployment settings");
    assert_eq!(params["_meta"]["cognition.ai/allowOther"], true);
    let props = params["requestedSchema"]["properties"].as_object().unwrap();
    assert_eq!(props["env"]["type"], "string");
    assert_eq!(props["env"]["title"], "Target");
    assert_eq!(props["env"]["description"], "Which environment?");
    assert_eq!(props["env"]["oneOf"][0]["const"], "staging");
    assert_eq!(props["env"]["oneOf"][1]["const"], "production");
    assert_eq!(props["q2"]["type"], "array");
    assert_eq!(props["q2"]["minItems"], 1);
    assert_eq!(props["q2"]["items"]["anyOf"][0]["const"], "lint");
    assert_eq!(props["q3"]["type"], "string");
    assert!(props["q3"].get("minLength").is_none());
    let req_ids = params["requestedSchema"]["required"].as_array().unwrap();
    assert_eq!(req_ids, &vec![json!("env"), json!("q2")]);

    let formatted = format_ask_question_tool_result(
        &json!({ "action": "accept", "content": { "env": "staging", "q2": ["lint"] } }),
        &metas,
    );
    assert_eq!(formatted["isError"], false);
    let parsed_text: Value =
        serde_json::from_str(formatted["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_text["status"], "answered");
    assert_eq!(parsed_text["answers"]["env"], "staging");
    assert_eq!(parsed_text["answers"]["q2"], json!(["lint"]));

    let cancelled = format_ask_question_tool_result(&json!({ "action": "cancel" }), &metas);
    let cancel_text: Value =
        serde_json::from_str(cancelled["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cancel_text["status"], "cancelled");

    // Empty questions list must fail validation cleanly.
    assert!(build_ask_question_elicitation_params(&json!({ "questions": [] })).is_err());

    // Antigravity normalization promotes `title` -> `description` and preserves qN/qN_other keys.
    let agy_raw = json!({
        "sessionId": "agy-s1",
        "mode": "form",
        "message": "The agent has 2 questions.",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "q1": {
                    "type": "string",
                    "title": "Which deploy target?",
                    "oneOf": [{ "const": "1", "title": "staging" }]
                },
                "q1_other": { "type": "string", "title": "Other" },
                "q2": {
                    "type": "string",
                    "title": "Ship now?",
                    "oneOf": [{ "const": "1", "title": "yes" }]
                },
                "q2_other": { "type": "string", "title": "Other" }
            }
        }
    });
    let agy_norm = normalize_antigravity_elicitation_params(agy_raw.clone());
    assert_eq!(
        agy_norm["requestedSchema"]["properties"]["q1"]["title"],
        "Question 1"
    );
    assert_eq!(
        agy_norm["requestedSchema"]["properties"]["q1"]["description"],
        "Which deploy target?"
    );
    assert_eq!(
        agy_norm["requestedSchema"]["properties"]["q2"]["title"],
        "Question 2"
    );
    assert_eq!(
        agy_norm["requestedSchema"]["properties"]["q2"]["description"],
        "Ship now?"
    );
    assert!(
        agy_norm["requestedSchema"]["properties"]
            .get("q1_other")
            .is_some()
    );

    // `maybe_extract_agy_elicitation_request` extracts and normalizes `elicitation/create` only.
    let line = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": "e-1",
        "method": "elicitation/create",
        "params": agy_raw
    }))
    .unwrap();
    let (id, extracted) = maybe_extract_agy_elicitation_request(&line).expect("extracted");
    assert_eq!(id, json!("e-1"));
    assert_eq!(
        extracted["requestedSchema"]["properties"]["q1"]["description"],
        "Which deploy target?"
    );
    assert!(
        maybe_extract_agy_elicitation_request(
            "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{}}"
        )
        .is_none()
    );

    // `maybe_rewrite_initialize_capabilities_line_for_state_path` injects `elicitation.form` when bridge state has relay.
    let tmp = make_temp_dir("t3j-agy-init-caps");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&jcode_dir).unwrap();
    let bridge_file = jcode_dir.join("t3-mcp-bridge.json");
    let init_line = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}"#;
    // Without bridge state -> unchanged.
    assert_eq!(
        maybe_rewrite_initialize_capabilities_line_for_state_path(init_line, &bridge_file),
        init_line
    );
    fs::write(
        &bridge_file,
        serde_json::to_string(&json!({
            "endpoint": "",
            "elicitationEndpoint": "127.0.0.1:45678",
            "elicitationToken": "secret-tok"
        }))
        .unwrap(),
    )
    .unwrap();
    let rewritten: Value = serde_json::from_str(
        &maybe_rewrite_initialize_capabilities_line_for_state_path(init_line, &bridge_file),
    )
    .unwrap();
    assert_eq!(
        rewritten["params"]["clientCapabilities"]["elicitation"]["form"],
        json!({})
    );
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn mcp_bridge_exposes_and_relays_ask_question_tool() {
    let tmp = make_temp_dir("t3j-mcp-ask-question");
    let home = tmp.join("home");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();

    let relay_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let relay_addr = relay_listener.local_addr().unwrap().to_string();
    let captured_relay = Arc::new(Mutex::new(Vec::<Value>::new()));
    let cap_clone = Arc::clone(&captured_relay);

    let relay_thread = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = relay_listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                cap_clone.lock().unwrap().push(req);
                let reply = json!({
                    "result": {
                        "action": "accept",
                        "content": { "db": "postgres" }
                    }
                });
                writeln!(stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
                let _ = stream.flush();
            }
        }
    });

    let bridge_state = tmp.join("bridge-state.json");
    fs::write(
        &bridge_state,
        serde_json::to_string(&json!({
            "endpoint": "",
            "elicitationEndpoint": relay_addr,
            "elicitationToken": "test-relay-token"
        }))
        .unwrap(),
    )
    .unwrap();

    let mut child = Command::new(bin_exe())
        .arg("mcp-bridge")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_JCODE_BRIDGE_STATE_PATH", &bridge_state)
        .env("JCODE_T3_BRIDGE_STATE_PATH", &bridge_state)
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());

        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"2025-06-18\"}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l1 = String::new();
        reader.read_line(&mut l1).unwrap();
        let init_resp: Value = serde_json::from_str(&l1).unwrap();
        assert_eq!(init_resp["id"], 1);

        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l2 = String::new();
        reader.read_line(&mut l2).unwrap();
        let list_resp: Value = serde_json::from_str(&l2).unwrap();
        assert_eq!(list_resp["id"], 2);
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert!(
            tools
                .iter()
                .any(|t| t["name"].as_str() == Some(ASK_QUESTION_TOOL_NAME)),
            "expected synthetic ask_question tool in tools/list: {tools:?}"
        );

        // Invalid call returns isError=true without hitting relay.
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": ASK_QUESTION_TOOL_NAME, "arguments": { "questions": [] } }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l3 = String::new();
        reader.read_line(&mut l3).unwrap();
        let err_resp: Value = serde_json::from_str(&l3).unwrap();
        assert_eq!(err_resp["result"]["isError"], true);

        // Valid call relays over TCP and returns structured answer.
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": ASK_QUESTION_TOOL_NAME,
                    "arguments": {
                        "questions": [{
                            "id": "db",
                            "header": "Database",
                            "question": "Pick database?",
                            "options": ["postgres", "sqlite"]
                        }]
                    }
                }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut l4 = String::new();
        reader.read_line(&mut l4).unwrap();
        let call_resp: Value = serde_json::from_str(&l4).unwrap();
        assert_eq!(call_resp["id"], 4);
        assert_eq!(call_resp["result"]["isError"], false);
        let parsed: Value =
            serde_json::from_str(call_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(parsed["status"], "answered");
        assert_eq!(parsed["answers"]["db"], "postgres");
    }

    assert!(child.wait().unwrap().success());
    let _ = relay_thread.join();

    let captured = captured_relay.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0]["token"], "test-relay-token");
    assert_eq!(captured[0]["params"]["mode"], "form");
    assert_eq!(
        captured[0]["params"]["_meta"]["cognition.ai/allowOther"],
        true
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn context_bloat_guard_clean_ask_question_swarm_strip_and_quota_helpers() {
    use t3code_jcode_acp::acp::labels::{
        is_provider_auth_or_unavailable_error, is_quota_or_rate_limit_error,
    };
    use t3code_jcode_acp::acp::plan::PlanTracker;
    use t3code_jcode_acp::acp::proxy::parse_quota_recovery_action;
    use t3code_jcode_acp::acp::tokens::TokenTracker;

    let tmp = make_temp_dir("phase234");
    let mut tracker = TokenTracker::new(tmp.join("tokens-config.json"));
    tracker.record_prompt_start(&json!(1), "s1");
    tracker.record_sideband_prompt_usage(
        "s1",
        json!({ "inputTokens": 150_000, "cachedReadTokens": 130_000, "outputTokens": 1200 }),
    );
    assert!(tracker.peek_sideband_prompt_usage("s1").is_some());

    // ask_question tool title stays clean without `· ~N tok` suffix
    let (aq_msg, _) = tracker.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-aq",
                "title": "Run ask_question",
                "status": "completed",
                "rawOutput": { "answers": { "q1": "yes" } }
            }
        }
    }));
    assert_eq!(aq_msg["params"]["update"]["title"], "Run ask_question");

    // 135k of a 1M window is only 13.5%: no high-context warning
    let _ = tracker.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": { "sessionUpdate": "usage_update", "used": 135_000, "size": 1_000_000 }
        }
    }));
    let (_, low_footer) = tracker
        .handle_prompt_completion(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "stopReason": "end_turn" }
        }))
        .expect("footer emitted");
    assert!(
        !low_footer.contains("high ctx"),
        "unexpected footer: {low_footer}"
    );

    // >= 50% of the window triggers the `/compact or delegate_task` guard
    tracker.record_prompt_start(&json!(1), "s1");
    let _ = tracker.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": { "sessionUpdate": "usage_update", "used": 600_000, "size": 1_000_000 }
        }
    }));
    let (_, footer) = tracker
        .handle_prompt_completion(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "stopReason": "end_turn" }
        }))
        .expect("footer emitted");
    assert!(
        footer.contains("high ctx · /compact or delegate_task"),
        "unexpected footer: {footer}"
    );

    // Swarm member `task_label` containing `<t3_code_instructions>` is stripped
    let mut plan = PlanTracker::new();
    let ev = json!({
        "members": [
            { "friendly_name": "coord", "status": "working", "task_label": "prefix <t3_code_instructions> secret" },
            { "friendly_name": "worker-1", "status": "completed", "detail": "Clean task" }
        ]
    });
    let updates = plan.emit_swarm_status("s1", ev.as_object().unwrap());
    let entries = updates[0]["params"]["update"]["plan"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries[0]["content"], "coord (working)");
    assert_eq!(entries[1]["content"], "worker-1: Clean task");

    // Quota/429 classifier & manual recovery action parser
    assert!(is_quota_or_rate_limit_error(&json!({
        "code": -32603,
        "message": "HTTP 429 RESOURCE_EXHAUSTED: quota limit reached"
    })));
    assert!(is_quota_or_rate_limit_error(&json!({
        "message": "Your AI credits balance is too low to continue."
    })));
    assert!(!is_quota_or_rate_limit_error(&json!({
        "code": -32602,
        "message": "Invalid parameter"
    })));
    assert_eq!(
        parse_quota_recovery_action(&json!({
            "result": { "action": "accept", "content": { "action": "model:deepseek-v4.1-flash" } }
        })),
        Some("model:deepseek-v4.1-flash".to_string())
    );
    assert_eq!(
        parse_quota_recovery_action(&json!({ "result": { "action": "cancel" } })),
        None
    );

    // Provider auth/unusable classifier & disable action parsing
    assert!(is_provider_auth_or_unavailable_error(&json!({
        "code": -32603,
        "message": "No tokens/providers left: no usable provider right now. GitHub Copilot is not authenticated."
    })));
    assert!(is_provider_auth_or_unavailable_error(&json!({
        "message": "HTTP 403 Forbidden"
    })));
    assert!(!is_provider_auth_or_unavailable_error(&json!({
        "message": "Context length exceeded: 200000 tokens"
    })));
    assert_eq!(
        parse_quota_recovery_action(&json!({
            "result": { "action": "accept", "content": { "action": "disable:copilot" } }
        })),
        Some("disable:copilot".to_string())
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn antigravity_usage_normalization_and_compaction_context_restore() {
    use t3code_jcode_acp::acp::tokens::{TokenTracker, normalize_antigravity_prompt_usage};

    // Antigravity reports `inputTokens` without cache reads; normalize to the standard ACP contract.
    let usage = normalize_antigravity_prompt_usage(
        &json!({ "inputTokens": 100, "outputTokens": 10, "cachedReadTokens": 900, "totalTokens": 110 }),
    );
    assert_eq!(usage["inputTokens"], 1000);
    assert_eq!(usage["totalTokens"], 1010);
    let plain = json!({ "inputTokens": 100, "outputTokens": 10 });
    assert_eq!(normalize_antigravity_prompt_usage(&plain), plain);

    // Heuristic compaction: `compaction_update` precedes the post-compaction `usage_update`.
    let tmp = make_temp_dir("t3j-compaction-order");
    let mut tracker = TokenTracker::new(tmp.join("tokens-config.json"));
    let usage_msg = |used: u64| {
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": "s1", "update": { "sessionUpdate": "usage_update", "used": used, "size": 1_000_000 } }
        })
    };
    let _ = tracker.apply_tool_inline_tokens(usage_msg(200_000));
    let (first, rest) = tracker.apply_tool_inline_tokens(usage_msg(50_000));
    assert_eq!(
        first["params"]["update"]["sessionUpdate"],
        "compaction_update"
    );
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0]["params"]["update"]["sessionUpdate"], "usage_update");
    assert_eq!(rest[0]["params"]["update"]["used"], 50_000);

    // Real compaction: follow-up `usage_update` restores post-compaction context.
    let restore = tracker
        .build_usage_update("s1", 42_000)
        .expect("usage_update after real compaction");
    assert_eq!(restore["params"]["update"]["used"], 42_000);
    assert_eq!(restore["params"]["update"]["size"], 1_000_000);

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn token_footer_styles_preview_and_selection() {
    use t3code_jcode_acp::acp::tokens::{
        FooterStyle, TokenTracker, preview_footers, read_tokens_config, write_tokens_config,
    };

    let preview = preview_footers(FooterStyle::Context);
    for style in FooterStyle::ALL {
        assert!(
            preview.contains(&format!("`{}`", style.as_str())),
            "{preview}"
        );
        assert_eq!(FooterStyle::parse(style.as_str()), Some(style));
    }
    assert!(preview.contains(
        "`context` (active): _198k/1.0m ctx (19%) · 7.0m in (97% cached) · 52k out · 110 tools_"
    ));
    assert!(preview.contains("`delta`: _+198k ctx · +52k out · 97% cached · 110 tools_"));
    assert!(
        preview
            .contains("`billing`: _+198k ctx · +238k new in (97% cached) · +52k out · 110 tools_")
    );
    assert!(
        preview
            .contains("`legacy`: _7.0m in (6.8m cached, 97%) · 52k out · +198k ctx · 110 tools_")
    );
    assert_eq!(FooterStyle::parse("nope"), None);

    // Selected style persists and drives the real footer.
    let tmp = make_temp_dir("t3j-footer-style");
    let cfg_path = tmp.join("tokens-config.json");
    let mut cfg = read_tokens_config(&cfg_path);
    assert_eq!(cfg.style, FooterStyle::Context);
    cfg.style = FooterStyle::Minimal;
    write_tokens_config(&cfg_path, &cfg).expect("write tokens-config.json");
    assert_eq!(read_tokens_config(&cfg_path).style, FooterStyle::Minimal);

    let mut tracker = TokenTracker::new(cfg_path);
    tracker.record_prompt_start(&json!(1), "s1");
    tracker.record_sideband_prompt_usage(
        "s1",
        json!({ "inputTokens": 1000, "outputTokens": 50, "cachedReadTokens": 9000 }),
    );
    let (_, footer) = tracker
        .handle_prompt_completion(
            &json!({ "jsonrpc": "2.0", "id": 1, "result": { "stopReason": "end_turn" } }),
        )
        .expect("footer");
    assert_eq!(footer, "\n\n_+50 out_");
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn token_footer_html_preview_and_mcp_html_render_detection() {
    use t3code_jcode_acp::acp::tokens::{FooterStyle, preview_footers_html};
    use t3code_jcode_acp::bridge::mcp_bridge::mcp_result_has_html_render;

    let html = preview_footers_html(FooterStyle::Delta);
    assert!(html.contains("<!doctype html>"));
    for style in FooterStyle::ALL {
        assert!(
            html.contains(&format!("/tokens {}", style.as_str())),
            "missing style {} in html",
            style.as_str()
        );
    }
    assert!(html.contains(r#"<div class="card active">"#));
    assert!(html.contains(r#"<span class="badge active">active</span>"#));
    assert!(html.contains("198k/1.0m ctx (19%)"));
    assert!(html.contains("+14k ctx"));

    assert!(mcp_result_has_html_render(&json!({
        "htmlRender": { "pageId": "p1", "title": "Preview" }
    })));
    assert!(mcp_result_has_html_render(&json!({
        "structuredContent": { "htmlRender": { "pageId": "p2" } }
    })));
    assert!(mcp_result_has_html_render(&json!({
        "content": [{ "type": "text", "text": r#"{"htmlRender":{"pageId":"p3"}}"# }]
    })));
    assert!(!mcp_result_has_html_render(&json!({
        "isError": true,
        "htmlRender": { "pageId": "p4" }
    })));
    assert!(!mcp_result_has_html_render(&json!({ "content": [] })));
}
