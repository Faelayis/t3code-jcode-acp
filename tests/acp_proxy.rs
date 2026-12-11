use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use t3code_jcode_acp::bridge::elicitation::send_elicitation_request_sync;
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
fn acp_proxy_end_to_end_catalog_menus_commands_plan_tokens_and_cleanup() {
    let tmp = make_temp_dir("t3j-acp-e2e");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(
        t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity"),
    )
    .unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(ws.join(".jcode").join("skills").join("ponytail")).unwrap();

    fs::write(
        ws.join(".jcode")
            .join("skills")
            .join("ponytail")
            .join("SKILL.md"),
        "---\nname: ponytail\ndescription: Smallest change\n---\n",
    )
    .unwrap();

    let h1 = sha256_hex(b"antigravity");
    let h2 = sha256_hex(b"antigravity_2");
    for (h, email) in [(&h1, "alice@example.com"), (&h2, "bob@example.com")] {
        let p = t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join(h)
            .join("antigravity-acp");
        fs::create_dir_all(&p).unwrap();
        fs::write(
            p.join("antigravity-oauth-token"),
            serde_json::to_string(&json!({ "id_token_email": email, "token": {} })).unwrap(),
        )
        .unwrap();
    }
    fs::write(
        t3_dir.join("userdata").join("settings.json"),
        serde_json::to_string(&json!({
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "displayName": "Gemini Pro (alice)" },
                "antigravity_2": { "driver": "antigravity", "displayName": "Gemini Pro (bob)" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let log_file = tmp.join("jcode-acp.log");
    let mut child = Command::new(bin_exe())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_LOG_PATH", &log_file)
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_ANTIGRAVITY_CLI")
        .env_remove("JCODE_SOCKET")
        .env_remove("JCODE_SHARED_DAEMON")
        .env_remove("T3CODE_JCODE_SHARED_DAEMON")
        .env_remove("JCODE_AG_STATE_PATH")
        .env_remove("T3CODE_JCODE_AG_STATE_PATH")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("T3CODE_JCODE_BRIDGE_STATE_PATH")
        .env_remove("JCODE_AG_PROFILE_HASH")
        .env_remove("T3CODE_JCODE_AG_PROFILE_HASH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let read_until_id =
        |reader: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Vec<Value> {
            let mut msgs = Vec::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "EOF waiting for id {target_id}");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let done = v.get("id").and_then(|x| x.as_i64()) == Some(target_id);
                msgs.push(v);
                if done {
                    break;
                }
            }
            msgs
        };

    // 1. initialize -> verify combined agentInfo.version + http/sse mcpCapabilities
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
    )
    .unwrap();
    stdin.flush().unwrap();
    let init_msgs = read_until_id(&mut reader, 1);
    let init_res = &init_msgs.last().unwrap()["result"];
    assert_eq!(
        init_res["agentInfo"]["version"],
        format!("{}+jcode.1.4.9", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(
        init_res["agentCapabilities"]["mcpCapabilities"]["http"],
        true
    );

    // 2. session/new -> verify unified model catalog, Provider + Account menus, and $skill rewrite
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": ws.to_string_lossy(),
                "mcpServers": [{
                    "name": "t3-code",
                    "url": "http://127.0.0.1:9999/mcp",
                    "headers": { "Authorization": "Bearer xyz", "t3-tool-exposure": "full" }
                }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let new_msgs = read_until_id(&mut reader, 2);
    let new_res = &new_msgs.last().unwrap()["result"];
    let cfg_opts = new_res["configOptions"].as_array().unwrap();
    let cfg_ids: Vec<&str> = cfg_opts.iter().map(|o| o["id"].as_str().unwrap()).collect();
    assert!(cfg_ids.contains(&"model"));
    assert!(cfg_ids.contains(&"provider"));
    assert!(cfg_ids.contains(&"reasoning_effort"));
    assert!(cfg_ids.contains(&"account"));

    // Verify tab_complete excluded & static _meta omitted on availableModels
    let avail_models = new_res["models"]["availableModels"].as_array().unwrap();
    assert!(!avail_models.iter().any(|m| m["modelId"] == "tab_complete"));
    assert!(avail_models[0].get("_meta").is_none());

    // Read following available_commands_update
    let mut cmd_line = String::new();
    reader.read_line(&mut cmd_line).unwrap();
    let cmd_upd: Value = serde_json::from_str(cmd_line.trim()).unwrap();
    let cmds = cmd_upd["params"]["update"]["availableCommands"]
        .as_array()
        .unwrap();
    assert!(cmds.iter().any(|c| c["name"] == "$ponytail"));
    assert!(cmds.iter().any(|c| c["name"] == "ag"));
    assert!(cmds.iter().any(|c| c["name"] == "usage"));

    // 3. Switch Account locally via session/set_config_option(account)
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": "bob" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let acc_msgs = read_until_id(&mut reader, 3);
    let acc_opts = acc_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let acc_cur = acc_opts.iter().find(|o| o["id"] == "account").unwrap()["currentValue"]
        .as_str()
        .unwrap();
    assert_eq!(acc_cur, format!("t3:{h2}"));

    // Read following config_option_update emitted on local account switch
    let mut cfg_line = String::new();
    reader.read_line(&mut cfg_line).unwrap();
    let cfg_upd: Value = serde_json::from_str(cfg_line.trim()).unwrap();
    assert_eq!(
        cfg_upd["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );

    // 4. Local /version, /status, /skills, /tokens
    for (id, cmd_txt, expect) in [
        (4, "/version", "t3code-jcode-acp v"),
        (5, "/status", "Antigravity:    bob"),
        (6, "/skills project", "$ponytail"),
        (7, "/tokens off", "Turn token footer: OFF"),
    ] {
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/prompt",
                "params": {
                    "sessionId": "sess-1",
                    "prompt": [{ "type": "text", "text": cmd_txt }]
                }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let msgs = read_until_id(&mut reader, id);
        let chunk_text = msgs
            .iter()
            .find_map(|m| {
                (m["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
                    .then(|| m["params"]["update"]["content"]["text"].as_str())
                    .flatten()
            })
            .unwrap();
        assert!(
            chunk_text.contains(expect),
            "missing {expect} in {chunk_text}"
        );
    }

    // 5. Prompt triggering broken-pipe single retry + $ponytail skill rewrite + plan_update + inline tokens
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-1",
                "prompt": [{ "type": "text", "text": "$ponytail TRIGGER_BROKEN_PIPE" }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let prompt_msgs = read_until_id(&mut reader, 8);
    assert!(prompt_msgs.iter().any(|m| {
        m.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|u| u.get("sessionUpdate"))
            == Some(&json!("plan_update"))
    }));
    assert!(prompt_msgs.iter().any(|m| {
        m.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|u| u.get("title"))
            .and_then(|t| t.as_str())
            .is_some_and(|s| s.contains("+250 tok"))
    }));
    assert!(prompt_msgs.iter().any(|m| {
        m.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|u| u.get("content"))
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
            .is_some_and(|s| s.contains("Load and use the \"ponytail\" skill"))
    }));

    // 5b. session/fork strips mcpServers; session/set_reasoning_effort suppresses unsupported error; leading-space `" /status"` passes through
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "session/fork",
            "params": {
                "sessionId": "sess-1",
                "cwd": ws.to_string_lossy(),
                "mcpServers": [{
                    "name": "t3-code",
                    "url": "http://127.0.0.1:9999/mcp"
                }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let fork_msgs = read_until_id(&mut reader, 9);
    assert_eq!(
        fork_msgs.last().unwrap()["result"]["sessionId"],
        "sess-fork-1"
    );

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "session/set_reasoning_effort",
            "params": { "sessionId": "sess-1", "effort": "unsupported_val" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let eff_msgs = read_until_id(&mut reader, 10);
    assert!(eff_msgs.last().unwrap()["result"]["configOptions"].is_array());

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-1",
                "prompt": [{ "type": "text", "text": " /status" }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let esc_msgs = read_until_id(&mut reader, 11);
    assert!(esc_msgs.iter().any(|m| {
        m.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|u| u.get("content"))
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
            .is_some_and(|s| s.contains("ECHO: /status"))
    }));

    // 6. Close gracefully via /close
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-1",
                "prompt": [{ "type": "text", "text": "/close" }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let close_msgs = read_until_id(&mut reader, 12);
    assert_eq!(
        close_msgs.last().unwrap()["result"]["stopReason"],
        "end_turn"
    );

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());

    // Confirm mock jcode received stripped mcpServers: [] on session/new & session/fork
    let log_str = fs::read_to_string(&log_file).unwrap();
    assert!(log_str.contains("\"mcpServers\":[]"));
    assert!(log_str.contains("--temporary-server"));
    assert!(log_str.contains("\"session/fork\""));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_claude_and_openai_oauth_account_menu_and_pinning() {
    let tmp = make_temp_dir("t3j-acp-oauth");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    fs::write(
        jcode_dir.join("auth.json"),
        serde_json::to_string(&json!({
            "anthropic_accounts": [
                { "label": "claude-1", "email": "alice@example.com", "subscription_type": "max" },
                { "label": "claude-2", "email": "bob@example.com" }
            ],
            "active_anthropic_account": "claude-1"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        jcode_dir.join("openai-auth.json"),
        serde_json::to_string(&json!({
            "openai_accounts": [
                { "label": "openai-1", "email": "alice@example.com" },
                { "label": "openai-2", "id_token": "hdr.eyJlbWFpbCI6ImJvYkBleGFtcGxlLmNvbSJ9.sig" }
            ],
            "active_openai_account": "openai-1"
        }))
        .unwrap(),
    )
    .unwrap();
    // Exclude `openai-2` from pool failover so Claude uses `Auto` while OpenAI uses `Default`.
    fs::write(
        jcode_dir.join("account-pool.json"),
        serde_json::to_string(&json!({ "excluded": ["openai:openai-2"] })).unwrap(),
    )
    .unwrap();

    let log_file = tmp.join("jcode-oauth.log");
    let mut child = Command::new(bin_exe())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_LOG_PATH", &log_file)
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_ANTIGRAVITY_CLI")
        .env_remove("JCODE_AG_STATE_PATH")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("JCODE_CROSS_PROVIDER_FAILOVER")
        .env_remove("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let read_until_id =
        |reader: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Vec<Value> {
            let mut msgs = Vec::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "EOF waiting for id {target_id}");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let done = v.get("id").and_then(|x| x.as_i64()) == Some(target_id);
                msgs.push(v);
                if done {
                    break;
                }
            }
            msgs
        };

    // 1. initialize + session/new
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 1);

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 2);
    // Drain trailing available_commands_update emitted on session/new.
    let mut cmd_line = String::new();
    reader.read_line(&mut cmd_line).unwrap();

    // 2. Switch to Claude model (`claude-opus-4.6`) -> Account menu shows Auto + 2 accounts.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "model", "value": "claude-opus-4.6" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let claude_msgs = read_until_id(&mut reader, 3);
    let claude_opts = claude_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let claude_acc = claude_opts.iter().find(|o| o["id"] == "account").unwrap();
    assert_eq!(claude_acc["currentValue"], "auto");
    let claude_acc_vals: Vec<&str> = claude_acc["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap())
        .collect();
    assert_eq!(claude_acc_vals, vec!["auto", "claude-1", "claude-2"]);
    assert_eq!(claude_acc["options"][0]["name"], "Auto (alice@example.com)");
    assert_eq!(
        claude_acc["options"][0]["description"],
        "Use J-Code active account & pool failover"
    );

    // 3. Pin `claude-2` via Account dropdown -> rewrites to `claude-oauth@claude-2:claude-opus-4.6`.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": "claude-2" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let pin_msgs = read_until_id(&mut reader, 4);
    let pin_opts = pin_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let pin_acc = pin_opts.iter().find(|o| o["id"] == "account").unwrap();
    assert_eq!(pin_acc["currentValue"], "claude-2");

    // 4. Switch to `claude-haiku-4.5` -> keeps pinned `claude-2` across model switches.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "model", "value": "claude-haiku-4.5" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let haiku_msgs = read_until_id(&mut reader, 5);
    let haiku_opts = haiku_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let haiku_acc = haiku_opts.iter().find(|o| o["id"] == "account").unwrap();
    assert_eq!(haiku_acc["currentValue"], "claude-2");

    // 5. Reset back to `auto` -> sends `claude-oauth:claude-haiku-4.5` and updates Account to `auto`.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": "auto" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let auto_msgs = read_until_id(&mut reader, 6);
    let auto_opts = auto_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let auto_acc = auto_opts.iter().find(|o| o["id"] == "account").unwrap();
    assert_eq!(auto_acc["currentValue"], "auto");

    // 6. Switch to OpenAI (`gpt-5.6-luna`) -> pool excluded `openai-2`, so Account shows `default`.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "model", "value": "gpt-5.6-luna" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let oai_msgs = read_until_id(&mut reader, 7);
    let oai_opts = oai_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let oai_acc = oai_opts.iter().find(|o| o["id"] == "account").unwrap();
    assert_eq!(oai_acc["currentValue"], "default");
    assert_eq!(oai_acc["options"][0]["name"], "Default (alice@example.com)");
    assert_eq!(
        oai_acc["options"][0]["description"],
        "Use J-Code active account"
    );
    assert_eq!(oai_acc["options"][2]["value"], "openai-2");
    assert_eq!(oai_acc["options"][2]["name"], "bob@example.com");

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": "openai-2" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let oai_pin_msgs = read_until_id(&mut reader, 8);
    let oai_pin_opts = oai_pin_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    assert_eq!(
        oai_pin_opts.iter().find(|o| o["id"] == "account").unwrap()["currentValue"],
        "openai-2"
    );

    // Explicit `"default"` and legacy `"auto"` both reset cleanly to `"default"` on OpenAI.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": "default" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let def_reset_msgs = read_until_id(&mut reader, 9);
    let def_reset_opts = def_reset_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    assert_eq!(
        def_reset_opts
            .iter()
            .find(|o| o["id"] == "account")
            .unwrap()["currentValue"],
        "default"
    );

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": "auto" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let legacy_reset_msgs = read_until_id(&mut reader, 10);
    let legacy_reset_opts = legacy_reset_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    assert_eq!(
        legacy_reset_opts
            .iter()
            .find(|o| o["id"] == "account")
            .unwrap()["currentValue"],
        "default"
    );

    // 7. Unknown OpenAI account fails locally with JSON-RPC -32602.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": "openai-999" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let err_msgs = read_until_id(&mut reader, 11);
    assert_eq!(err_msgs.last().unwrap()["error"]["code"], -32602);

    // 8. Switch to Z.AI (`glm-5`) -> Account menu is hidden.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "model", "value": "glm-5" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let zai_msgs = read_until_id(&mut reader, 12);
    let zai_opts = zai_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    assert!(zai_opts.iter().all(|o| o["id"] != "account"));

    // Close gracefully.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "session/prompt",
            "params": { "sessionId": "sess-1", "prompt": [{ "type": "text", "text": "/close" }] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 13);
    drop(stdin);
    assert!(child.wait().unwrap().success());

    let log_str = fs::read_to_string(&log_file).unwrap();
    assert!(log_str.contains("\"claude-oauth@claude-2:claude-opus-4.6\""));
    assert!(log_str.contains("\"claude-oauth@claude-2:claude-haiku-4.5\""));
    assert!(log_str.contains("\"claude-oauth:claude-haiku-4.5\""));
    assert!(log_str.contains("\"openai-oauth@openai-2:gpt-5.6-luna\""));
    assert!(log_str.contains("\"openai-oauth:gpt-5.6-luna\""));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_default_model_fallback_uses_highest_ranked_provider() {
    let tmp = make_temp_dir("t3j-acp-default-model");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    fs::write(
        jcode_dir.join("acp-config.json"),
        serde_json::to_string(&json!({ "providerOrder": ["openai", "antigravity"] })).unwrap(),
    )
    .unwrap();

    let log_file = tmp.join("jcode-default-model.log");
    let mut child = Command::new(bin_exe())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_SESSION_NEW_MODEL", "default")
        .env("MOCK_LOG_PATH", &log_file)
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_ANTIGRAVITY_CLI")
        .env_remove("JCODE_SOCKET")
        .env_remove("JCODE_SHARED_DAEMON")
        .env_remove("T3CODE_JCODE_SHARED_DAEMON")
        .env_remove("JCODE_AG_STATE_PATH")
        .env_remove("T3CODE_JCODE_AG_STATE_PATH")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("T3CODE_JCODE_BRIDGE_STATE_PATH")
        .env_remove("JCODE_AG_PROFILE_HASH")
        .env_remove("T3CODE_JCODE_AG_PROFILE_HASH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let read_until_id =
        |reader: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Vec<Value> {
            let mut msgs = Vec::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "EOF waiting for id {target_id}");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let done = v.get("id").and_then(|x| x.as_i64()) == Some(target_id);
                msgs.push(v);
                if done {
                    break;
                }
            }
            msgs
        };

    // 1. initialize + session/new -> verify initial `"default"` resolves to `gpt-5.6-luna` (openai),
    // not `claude-opus-4.6` (`exposed_list[0]`).
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 1);

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let new_msgs = read_until_id(&mut reader, 2);
    let new_res = &new_msgs.last().unwrap()["result"];
    assert_eq!(
        new_res["models"]["availableModels"][0]["modelId"],
        "claude-opus-4.6"
    );
    assert_eq!(new_res["models"]["currentModelId"], "gpt-5.6-luna");
    let new_opts = new_res["configOptions"].as_array().unwrap();
    assert_eq!(
        new_opts.iter().find(|o| o["id"] == "model").unwrap()["currentValue"],
        "gpt-5.6-luna"
    );
    assert_eq!(
        new_opts.iter().find(|o| o["id"] == "provider").unwrap()["currentValue"],
        "openai"
    );
    // Drain trailing available_commands_update emitted on session/new.
    let mut cmd_line = String::new();
    reader.read_line(&mut cmd_line).unwrap();

    // 2. Explicit `session/set_config_option(model, "default")` resolves to `gpt-5.6-luna` (`openai:gpt-5.6-luna`).
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "model", "value": "default" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let def_msgs = read_until_id(&mut reader, 3);
    let def_opts = def_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    assert_eq!(
        def_opts.iter().find(|o| o["id"] == "model").unwrap()["currentValue"],
        "gpt-5.6-luna"
    );

    // 3. `/provider disable openai` reconciles disappeared `gpt-5.6-luna` to `claude-sonnet-4.6`
    // (first model of next-highest provider `antigravity`), NOT `claude-opus-4.6`.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/prompt",
            "params": { "sessionId": "sess-1", "prompt": [{ "type": "text", "text": "/provider disable openai" }] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let dis_msgs = read_until_id(&mut reader, 4);
    let cfg_upd = dis_msgs
        .iter()
        .find(|m| {
            m.get("params")
                .and_then(|p| p.get("update"))
                .and_then(|u| u.get("sessionUpdate"))
                == Some(&json!("config_option_update"))
        })
        .expect("missing config_option_update on /provider disable openai");
    let upd_opts = cfg_upd["params"]["update"]["configOptions"]
        .as_array()
        .unwrap();
    assert_eq!(
        upd_opts.iter().find(|o| o["id"] == "model").unwrap()["currentValue"],
        "claude-sonnet-4.6"
    );
    assert_eq!(
        upd_opts.iter().find(|o| o["id"] == "provider").unwrap()["currentValue"],
        "antigravity"
    );

    // 4. Close gracefully.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "session/prompt",
            "params": { "sessionId": "sess-1", "prompt": [{ "type": "text", "text": "/close" }] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 5);
    drop(stdin);
    assert!(child.wait().unwrap().success());

    let log_str = fs::read_to_string(&log_file).unwrap();
    assert!(log_str.contains("\"openai:gpt-5.6-luna\""));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn antigravity_session_not_found_classifier_and_mapping_helpers() {
    use t3code_jcode_acp::accounts::discovery::{
        ActiveAccountState, prune_mismatched_antigravity_session_mappings,
        read_session_antigravity_account, resolve_stored_session_antigravity_account,
        write_session_antigravity_account,
    };
    use t3code_jcode_acp::acp::labels::{
        is_antigravity_session_not_found_error, is_likely_auth_error_message,
    };
    use t3code_jcode_acp::core::paths::AppPaths;

    let session_not_found_msg = "Restore Antigravity ACP conversation with session/load. Existing context was preserved, no new prompt was sent: ACP session/load failed: Session not found: cb1a89af-7dd5-438f-aeb9-f3e41303687a (code -32002). Check agy authentication and configuration";
    assert!(is_antigravity_session_not_found_error(&json!({
        "code": -32000,
        "message": session_not_found_msg
    })));
    assert!(!is_likely_auth_error_message(session_not_found_msg));
    assert!(!is_antigravity_session_not_found_error(&json!({
        "code": -32000,
        "message": "HTTP 429 rate limit exceeded"
    })));
    assert!(!is_antigravity_session_not_found_error(&json!({
        "code": -32000,
        "message": "Antigravity is not signed in (ACP session/load: authentication required)"
    })));

    let tmp = make_temp_dir("t3j-ag-session-helpers");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let h1 = sha256_hex(b"antigravity");
    let h2 = sha256_hex(b"antigravity_2");
    for (h, email) in [(&h1, "alice@example.com"), (&h2, "bob@example.com")] {
        let p = t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join(h)
            .join("antigravity-acp");
        fs::create_dir_all(p.join("conversations")).unwrap();
        fs::write(
            p.join("antigravity-oauth-token"),
            serde_json::to_string(&json!({ "id_token_email": email, "token": {} })).unwrap(),
        )
        .unwrap();
    }
    fs::write(
        t3_dir.join("userdata").join("settings.json"),
        serde_json::to_string(&json!({
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "displayName": "Gemini Pro (alice)" },
                "antigravity_2": { "driver": "antigravity", "displayName": "Gemini Pro (bob)" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Seed legacy conversation .db in bob's profile (`h2`) with J-Code's mapping file.
    let bob_db = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(&h2)
        .join("antigravity-acp")
        .join("conversations")
        .join("conv-bob-1.db");
    fs::write(&bob_db, "sqlite-placeholder").unwrap();
    let mappings_dir = jcode_dir.join("antigravity-acp-sessions");
    fs::create_dir_all(&mappings_dir).unwrap();
    let mapping_file = mappings_dir.join("legacy-mapping.json");
    fs::write(
        &mapping_file,
        serde_json::to_string(&json!({
            "version": 1,
            "scope": { "appSessionId": "sess-legacy", "cwd": "/tmp", "executable": "/bin/agy-shim" },
            "sessionId": "conv-bob-1"
        }))
        .unwrap(),
    )
    .unwrap();

    let paths = AppPaths {
        home_dir: home.clone(),
        local_appdata: home.join("AppData").join("Local"),
        appdata: home.join("AppData").join("Roaming"),
        t3_dir: t3_dir.clone(),
        jcode_dir: jcode_dir.clone(),
        jcode_bin: "jcode".to_string(),
        agy_bin: "agy".to_string(),
        agy_shim_path: jcode_dir.join("bin").join("agy-shim"),
    };

    // Legacy fallback infers bob (`h2`) directly from the conversation `.db` owner.
    let inferred = resolve_stored_session_antigravity_account(&paths, "sess-legacy")
        .expect("should infer bob from conversation .db");
    assert_eq!(inferred.hash, h2);
    assert_eq!(inferred.email, "bob@example.com");

    // Pruning against bob (`h2`) keeps the matching mapping intact.
    assert_eq!(
        prune_mismatched_antigravity_session_mappings(&paths, "sess-legacy", &inferred),
        0
    );
    assert!(mapping_file.exists());

    // Persisting per-session state overrides legacy lookup on subsequent reads.
    let alice_state = ActiveAccountState {
        mode: "t3".to_string(),
        hash: h1.clone(),
        alias: "alice".to_string(),
        email: "alice@example.com".to_string(),
        updated_at: Some(12345),
    };
    write_session_antigravity_account(&jcode_dir, "sess-legacy", &alice_state).unwrap();
    assert_eq!(
        read_session_antigravity_account(&jcode_dir, "sess-legacy")
            .unwrap()
            .hash,
        h1
    );
    assert_eq!(
        resolve_stored_session_antigravity_account(&paths, "sess-legacy")
            .unwrap()
            .hash,
        h1
    );

    // Pruning against alice (`h1`) deletes the cross-profile mapping belonging to bob (`h2`).
    assert_eq!(
        prune_mismatched_antigravity_session_mappings(&paths, "sess-legacy", &alice_state),
        1
    );
    assert!(!mapping_file.exists());

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_restores_session_account_on_cold_load_and_recovers_stale_session_not_found() {
    let tmp = make_temp_dir("t3j-acp-cold-load");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let h1 = sha256_hex(b"antigravity");
    let h2 = sha256_hex(b"antigravity_2");
    for (h, email) in [(&h1, "alice@example.com"), (&h2, "bob@example.com")] {
        let p = t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join(h)
            .join("antigravity-acp");
        fs::create_dir_all(&p).unwrap();
        fs::write(
            p.join("antigravity-oauth-token"),
            serde_json::to_string(&json!({ "id_token_email": email, "token": {} })).unwrap(),
        )
        .unwrap();
    }
    fs::write(
        t3_dir.join("userdata").join("settings.json"),
        serde_json::to_string(&json!({
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "displayName": "Gemini Pro (alice)" },
                "antigravity_2": { "driver": "antigravity", "displayName": "Gemini Pro (bob)" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    // Create a placeholder `agy-shim` binary so the proxy exercises isolated per-thread state
    // (leaving global `ag-active.json` untouched on `session/set_config_option(account)`).
    let shim_dir = jcode_dir.join("bin");
    fs::create_dir_all(&shim_dir).unwrap();
    let shim_name = if cfg!(windows) {
        "agy-shim.exe"
    } else {
        "agy-shim"
    };
    fs::write(shim_dir.join(shim_name), "shim-placeholder").unwrap();

    // Global ag-active.json points to alice (`h1`).
    fs::write(
        jcode_dir.join("ag-active.json"),
        serde_json::to_string(&json!({
            "mode": "t3",
            "hash": h1,
            "alias": "alice",
            "email": "alice@example.com"
        }))
        .unwrap(),
    )
    .unwrap();

    let spawn_proxy = |log_path: &PathBuf| {
        Command::new(bin_exe())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("T3CODE_HOME", &t3_dir)
            .env("T3_HOME", &t3_dir)
            .env("JCODE_HOME", &jcode_dir)
            .env("JCODE_BIN", mock_cli_exe())
            .env("MOCK_CLI_MODE", "jcode")
            .env("MOCK_LOG_PATH", log_path)
            .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
            .env_remove("T3_ACP_MCP_ENDPOINT")
            .env_remove("T3_ACP_MCP_AUTHORIZATION")
            .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
            .env_remove("JCODE_ANTIGRAVITY_CLI")
            .env_remove("JCODE_SOCKET")
            .env_remove("JCODE_SHARED_DAEMON")
            .env_remove("T3CODE_JCODE_SHARED_DAEMON")
            .env_remove("JCODE_AG_STATE_PATH")
            .env_remove("T3CODE_JCODE_AG_STATE_PATH")
            .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
            .env_remove("T3CODE_JCODE_BRIDGE_STATE_PATH")
            .env_remove("JCODE_AG_PROFILE_HASH")
            .env_remove("T3CODE_JCODE_AG_PROFILE_HASH")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };

    let read_until_id =
        |reader: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Vec<Value> {
            let mut msgs = Vec::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "EOF waiting for id {target_id}");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let done = v.get("id").and_then(|x| x.as_i64()) == Some(target_id);
                msgs.push(v);
                if done {
                    break;
                }
            }
            msgs
        };

    // --- Proxy #1: create `sess-1`, switch account to `bob` (`h2`), then shut down. ---
    let log1 = tmp.join("proxy1.log");
    {
        let mut child = spawn_proxy(&log1);
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());

        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let _ = read_until_id(&mut reader, 1);

        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let _ = read_until_id(&mut reader, 2);
        let mut cmd_line = String::new();
        reader.read_line(&mut cmd_line).unwrap();

        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "session/set_config_option",
                "params": { "sessionId": "sess-1", "configId": "account", "value": format!("t3:{h2}") }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let sw_msgs = read_until_id(&mut reader, 3);
        let sw_opts = sw_msgs.last().unwrap()["result"]["configOptions"]
            .as_array()
            .unwrap();
        assert_eq!(
            sw_opts.iter().find(|o| o["id"] == "account").unwrap()["currentValue"],
            format!("t3:{h2}")
        );
        let mut upd_line = String::new();
        reader.read_line(&mut upd_line).unwrap();

        drop(stdin);
        assert!(child.wait().unwrap().success());
    }

    // Seed a stale Antigravity session mapping for `sess-1` to test Layer 3 recovery on `-32002`.
    let mappings_dir = jcode_dir.join("antigravity-acp-sessions");
    fs::create_dir_all(&mappings_dir).unwrap();
    let stale_mapping = mappings_dir.join("stale-session.json");
    fs::write(
        &stale_mapping,
        serde_json::to_string(&json!({
            "version": 1,
            "scope": { "appSessionId": "sess-1", "cwd": ws.to_string_lossy(), "executable": "/bin/agy-shim" },
            "sessionId": "cb1a89af-7dd5-438f-aeb9-f3e41303687a"
        }))
        .unwrap(),
    )
    .unwrap();

    // --- Proxy #2: cold resume `sess-1` -> restores `bob` (`h2`), keeps global `ag-active.json` on `alice`,
    // and transparently recovers from a single stale `session/load` `-32002` error. ---
    let log2 = tmp.join("proxy2.log");
    {
        let mut child = spawn_proxy(&log2);
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());

        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
        )
        .unwrap();
        stdin.flush().unwrap();
        let _ = read_until_id(&mut reader, 1);

        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/load",
                "params": { "sessionId": "sess-1", "cwd": ws.to_string_lossy(), "mcpServers": [] }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let load_msgs = read_until_id(&mut reader, 2);
        let load_opts = load_msgs.last().unwrap()["result"]["configOptions"]
            .as_array()
            .unwrap();
        assert_eq!(
            load_opts.iter().find(|o| o["id"] == "account").unwrap()["currentValue"],
            format!("t3:{h2}"),
            "cold session/load should restore bob's per-session account instead of falling back to global alice"
        );

        // Global ag-active.json must remain on alice (`h1`) so other threads are unaffected.
        let global_raw: Value =
            serde_json::from_str(&fs::read_to_string(jcode_dir.join("ag-active.json")).unwrap())
                .unwrap();
        assert_eq!(global_raw["hash"], h1);

        // Send a prompt that triggers J-Code's `-32002 Session not found` once: proxy must prune
        // `stale-session.json`, emit a reset notice, and transparently retry once to completion.
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "session/prompt",
                "params": {
                    "sessionId": "sess-1",
                    "prompt": [{ "type": "text", "text": "TRIGGER_SESSION_NOT_FOUND hello" }]
                }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let prompt_msgs = read_until_id(&mut reader, 3);
        let final_reply = prompt_msgs.last().unwrap();
        assert_eq!(final_reply["result"]["stopReason"], "end_turn");
        assert!(
            !stale_mapping.exists(),
            "stale Antigravity session mapping should be deleted during -32002 recovery"
        );
        let joined_chunks: String = prompt_msgs
            .iter()
            .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
            .collect();
        assert!(joined_chunks.contains("Antigravity session reset"));
        assert!(joined_chunks.contains("ECHO:TRIGGER_SESSION_NOT_FOUND hello"));

        drop(stdin);
        assert!(child.wait().unwrap().success());
    }

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_relays_reverse_elicitation_and_handles_cancel() {
    let tmp = make_temp_dir("t3j-acp-elicitation");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let log_file = tmp.join("jcode-elicit.log");
    let mut child = Command::new(bin_exe())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_LOG_PATH", &log_file)
        .env("T3CODE_JCODE_SHARED_DAEMON", "1")
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_ANTIGRAVITY_CLI")
        .env_remove("JCODE_SOCKET")
        .env_remove("JCODE_SHARED_DAEMON")
        .env_remove("JCODE_AG_STATE_PATH")
        .env_remove("T3CODE_JCODE_AG_STATE_PATH")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("T3CODE_JCODE_BRIDGE_STATE_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let read_until_id =
        |reader: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Vec<Value> {
            let mut msgs = Vec::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "EOF waiting for id {target_id}");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let done = v.get("id").and_then(|x| x.as_i64()) == Some(target_id);
                msgs.push(v);
                if done {
                    break;
                }
            }
            msgs
        };

    // 1. Initialize advertising T3 Code's `clientCapabilities.elicitation.form` capability.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": { "elicitation": { "form": {} } }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 1);

    // 2. Create session so `active_session_id` is populated (`sess-1`).
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 2);
    // Drain trailing available_commands_update notification.
    let mut cmd_line = String::new();
    reader.read_line(&mut cmd_line).unwrap();

    // 3. Read BridgeState written by proxy and extract loopback elicitation endpoint + token.
    let bridge_raw: Value =
        serde_json::from_str(&fs::read_to_string(jcode_dir.join("t3-mcp-bridge.json")).unwrap())
            .unwrap();
    let endpoint = bridge_raw["elicitationEndpoint"]
        .as_str()
        .expect("elicitationEndpoint present")
        .to_string();
    let token = bridge_raw["elicitationToken"]
        .as_str()
        .expect("elicitationToken present")
        .to_string();

    // 4. Wrong token is rejected immediately without reaching T3 Code.
    let bad_auth = send_elicitation_request_sync(
        &endpoint,
        "wrong-token",
        json!({ "mode": "form", "message": "Hi", "requestedSchema": { "type": "object", "properties": {} } }),
        5_000,
    );
    assert!(bad_auth.is_err());

    // 5. Valid relay request emits reverse `elicitation/create` to T3 Code and resolves on reply.
    let ep_clone = endpoint.clone();
    let tok_clone = token.clone();
    let relay_handle = std::thread::spawn(move || {
        send_elicitation_request_sync(
            &ep_clone,
            &tok_clone,
            json!({
                "mode": "form",
                "message": "Choose DB",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "q1": {
                            "type": "string",
                            "title": "Database",
                            "description": "Which DB?",
                            "oneOf": [{ "const": "pg", "title": "Postgres" }]
                        }
                    },
                    "required": ["q1"]
                }
            }),
            10_000,
        )
    });

    let elicit_req: Value = loop {
        let mut elicit_line = String::new();
        reader.read_line(&mut elicit_line).unwrap();
        let msg: Value = serde_json::from_str(elicit_line.trim()).unwrap();
        if msg["method"] == "session/update" {
            continue;
        }
        break msg;
    };
    assert_eq!(elicit_req["method"], "elicitation/create");
    assert_eq!(elicit_req["params"]["sessionId"], "sess-1");
    let elicit_id = elicit_req["id"].clone();
    assert!(elicit_id.as_str().is_some());

    // Send T3 Code's answer back on stdin -> proxy must intercept and resolve the relay call.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": elicit_id,
            "result": { "action": "accept", "content": { "q1": "pg" } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let relay_res = relay_handle.join().unwrap().expect("relay succeeded");
    assert_eq!(relay_res["action"], "accept");
    assert_eq!(relay_res["content"]["q1"], "pg");

    // 6. Pending elicitation unblocks with `action: "cancel"` when T3 Code sends `session/cancel`.
    let ep_clone2 = endpoint.clone();
    let tok_clone2 = token.clone();
    let cancel_handle = std::thread::spawn(move || {
        send_elicitation_request_sync(
            &ep_clone2,
            &tok_clone2,
            json!({
                "mode": "form",
                "message": "Waiting",
                "requestedSchema": { "type": "object", "properties": { "q1": { "type": "string" } } }
            }),
            10_000,
        )
    });

    let mut elicit_line2 = String::new();
    reader.read_line(&mut elicit_line2).unwrap();
    let elicit_req2: Value = serde_json::from_str(elicit_line2.trim()).unwrap();
    assert_eq!(elicit_req2["method"], "elicitation/create");

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": "sess-1" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let cancel_res = cancel_handle.join().unwrap().expect("cancel unblocked");
    assert_eq!(cancel_res["action"], "cancel");

    drop(stdin);
    assert!(child.wait().unwrap().success());

    // Reverse JSON-RPC reply must never leak through to `jcode acp`.
    let log_str = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        !log_str.contains("t3code-jcode-elicit-"),
        "reverse elicitation response must not be forwarded to jcode acp: {log_str}"
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_auto_syncs_commands_and_new_skills_without_reload() {
    let tmp = make_temp_dir("t3j-acp-auto-reload");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    // Seed one initial workspace skill before session/load.
    let skill_a_dir = ws.join(".claude").join("skills").join("alpha-skill");
    fs::create_dir_all(&skill_a_dir).unwrap();
    fs::write(
        skill_a_dir.join("SKILL.md"),
        "---\nname: alpha-skill\ndescription: Initial workspace skill\n---\nBody\n",
    )
    .unwrap();

    let log_file = tmp.join("mock.log");
    let mut child = Command::new(bin_exe())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_LOG_PATH", &log_file)
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_ANTIGRAVITY_CLI")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let read_until_id = |r: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Value {
        loop {
            let mut line = String::new();
            let n = r.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF waiting for id {target_id}");
            let v: Value = serde_json::from_str(line.trim()).unwrap();
            if v.get("id") == Some(&json!(target_id)) {
                return v;
            }
        }
    };

    // 1. Initialize.
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": 1 } })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _init_resp = read_until_id(&mut reader, 1);

    // 2. `session/load` (even though mock_cli emits no available_commands_update on load,
    //    the proxy auto-emits normalized commands + `$alpha-skill` right after the reply).
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/load",
            "params": {
                "sessionId": "sess-loaded-1",
                "cwd": ws.to_string_lossy(),
                "mcpServers": []
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let load_resp = read_until_id(&mut reader, 2);
    assert_eq!(load_resp["result"]["sessionId"], "sess-loaded-1");

    let mut first_cmds_line = String::new();
    reader.read_line(&mut first_cmds_line).unwrap();
    let first_cmds: Value = serde_json::from_str(first_cmds_line.trim()).unwrap();
    assert_eq!(
        first_cmds["params"]["update"]["sessionUpdate"],
        "available_commands_update"
    );
    let first_names: Vec<&str> = first_cmds["params"]["update"]["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    assert!(first_names.contains(&"$alpha-skill"));
    assert!(!first_names.contains(&"experiments"));

    // 3. Add a brand-new skill on disk while the session is already open (no `/reload` run!).
    let skill_b_dir = ws.join(".agents").join("skills").join("fresh-skill");
    fs::create_dir_all(&skill_b_dir).unwrap();
    fs::write(
        skill_b_dir.join("SKILL.md"),
        "---\nname: fresh-skill\ndescription: Added mid-session\n---\nBody\n",
    )
    .unwrap();

    // 4. Send `session/prompt` using `$fresh-skill`: proxy auto-emits refreshed commands AND
    //    expands `$fresh-skill` without requiring `/reload`.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-loaded-1",
                "prompt": [{ "type": "text", "text": "Please run $fresh-skill now" }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut saw_refreshed_fresh_skill = false;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF waiting for prompt reply");
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|u| u.get("sessionUpdate"))
            .and_then(|s| s.as_str())
            == Some("available_commands_update")
        {
            let names: Vec<&str> = v["params"]["update"]["availableCommands"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|c| c["name"].as_str())
                .collect();
            if names.contains(&"$fresh-skill") {
                saw_refreshed_fresh_skill = true;
            }
        }
        if v.get("id") == Some(&json!(3)) {
            break;
        }
    }
    assert!(
        saw_refreshed_fresh_skill,
        "proxy must auto-emit available_commands_update with $fresh-skill without /reload"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());

    let log_str = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        log_str.contains("Load and use skill") && log_str.contains("fresh-skill"),
        "prompt must expand newly added $fresh-skill without /reload: {log_str}"
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_prompts_experiment_ask_ui_and_handles_disable() {
    let tmp = make_temp_dir("t3j-acp-exp-ask");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    let empty_res = tmp.join("empty-resources");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&empty_res).unwrap();

    // Provide a minimal valid unpatched `server.asar` so the Ask UI triggers deterministically
    // even on hosts without a system Electron T3 Code install (e.g. CI or standalone SEA hosts).
    let header_json = br#"{"files":{}}"#;
    let json_len = header_json.len() as u32;
    let padded_len = (json_len + 3) & !3;
    let mut asar_bytes = Vec::new();
    asar_bytes.extend_from_slice(&4u32.to_le_bytes());
    asar_bytes.extend_from_slice(&(padded_len + 8).to_le_bytes());
    asar_bytes.extend_from_slice(&(padded_len + 4).to_le_bytes());
    asar_bytes.extend_from_slice(&json_len.to_le_bytes());
    asar_bytes.extend_from_slice(header_json);
    asar_bytes.resize(16 + padded_len as usize, 0);
    fs::write(empty_res.join("server.asar"), asar_bytes).unwrap();

    let settings_path = t3_dir.join("userdata").join("settings.json");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&json!({
            "providerInstances": {
                "jcode": {
                    "enabled": true,
                    "config": {
                        "source": "local",
                        "commandPath": "t3code-jcode-acp",
                        "commandArgs": ["--experiment=subagents"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let log_file = tmp.join("jcode-exp-ask.log");
    let mut child = Command::new(bin_exe())
        .arg("--experiment=subagents")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("T3CODE_RESOURCES_DIR", &empty_res)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_LOG_PATH", &log_file)
        .env("T3CODE_JCODE_SHARED_DAEMON", "1")
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3CODE_JCODE_PATCHED_CAPS")
        .env_remove("T3CODE_JCODE_EXPERIMENTS")
        .env_remove("JCODE_SOCKET")
        .env_remove("JCODE_SHARED_DAEMON")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    // 1. Initialize with `elicitation.form` capability.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": { "elicitation": { "form": {} } }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(1)) {
            break;
        }
    }

    // 2. Open session.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(2)) {
            break;
        }
    }

    // 3. First prompt must emit notice + reverse `elicitation/create` Ask UI before forwarding.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-1",
                "prompt": [{ "type": "text", "text": "hello" }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut saw_notice = false;
    let elicit_id: Value;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("method").and_then(Value::as_str) == Some("session/update")
            && v.pointer("/params/update/content/text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains("Experiments:"))
        {
            saw_notice = true;
        }
        if v.get("method").and_then(Value::as_str) == Some("elicitation/create") {
            let options = v
                .pointer("/params/requestedSchema/properties/action/oneOf")
                .and_then(Value::as_array)
                .expect("experiment Ask UI oneOf options");
            assert_eq!(options.len(), 3);
            elicit_id = v.get("id").cloned().unwrap();
            break;
        }
    }
    assert!(saw_notice, "expected Experiments notice before Ask UI");

    // 4. Reply "disable" -> proxy disables experiments, removes flag from settings.json, and forwards prompt 3.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": elicit_id,
            "result": { "action": "accept", "content": { "action": "disable" } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut saw_disabled_chunk = false;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("method").and_then(Value::as_str) == Some("session/update")
            && v.pointer("/params/update/content/text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains("Disabled experiments"))
        {
            saw_disabled_chunk = true;
        }
        if v.get("id") == Some(&json!(3)) {
            break;
        }
    }
    assert!(
        saw_disabled_chunk,
        "expected Disabled experiments confirmation chunk"
    );

    let updated_settings: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        updated_settings["providerInstances"]["jcode"]["config"]["commandArgs"],
        json!([])
    );

    // 5. Second prompt must NOT trigger the Ask UI again.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-1",
                "prompt": [{ "type": "text", "text": "second" }]
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_ne!(
            v.get("method").and_then(Value::as_str),
            Some("elicitation/create"),
            "Ask UI must only prompt once per proxy session"
        );
        if v.get("id") == Some(&json!(4)) {
            break;
        }
    }

    drop(stdin);
    assert!(child.wait().unwrap().success());
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_autorestart_claims_slot_once_then_falls_back_to_ask_ui() {
    let tmp = make_temp_dir("t3j-acp-exp-autorestart");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    let fake_res = tmp.join("empty-resources");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&fake_res).unwrap();

    // Minimal valid unpatched `server.asar` in an isolated dir (no real T3 exe nearby).
    let header_json = br#"{"files":{}}"#;
    let json_len = header_json.len() as u32;
    let padded_len = (json_len + 3) & !3;
    let mut asar_bytes = Vec::new();
    asar_bytes.extend_from_slice(&4u32.to_le_bytes());
    asar_bytes.extend_from_slice(&(padded_len + 8).to_le_bytes());
    asar_bytes.extend_from_slice(&(padded_len + 4).to_le_bytes());
    asar_bytes.extend_from_slice(&json_len.to_le_bytes());
    asar_bytes.extend_from_slice(header_json);
    asar_bytes.resize(16 + padded_len as usize, 0);
    fs::write(fake_res.join("server.asar"), asar_bytes).unwrap();

    let spawn_proxy = |log_name: &str| {
        Command::new(bin_exe())
            .arg("--experiment=autorestart")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("T3CODE_HOME", &t3_dir)
            .env("T3_HOME", &t3_dir)
            .env("JCODE_HOME", &jcode_dir)
            .env("T3CODE_RESOURCES_DIR", &fake_res)
            .env("JCODE_BIN", mock_cli_exe())
            .env("MOCK_CLI_MODE", "jcode")
            .env("MOCK_LOG_PATH", tmp.join(log_name))
            .env("T3CODE_JCODE_SHARED_DAEMON", "1")
            .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
            .env_remove("T3CODE_JCODE_PATCHED_CAPS")
            .env_remove("T3CODE_JCODE_EXPERIMENTS")
            .env_remove("JCODE_SOCKET")
            .env_remove("JCODE_SHARED_DAEMON")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };

    // Run 1: claims the one-shot restart slot, writes stamp, and does NOT emit Ask UI.
    let mut child1 = spawn_proxy("run1.log");
    let mut stdin1 = child1.stdin.take().unwrap();
    let mut reader1 = BufReader::new(child1.stdout.take().unwrap());
    writeln!(
        stdin1,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": { "elicitation": { "form": {} } }
            }
        })
    )
    .unwrap();
    stdin1.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader1.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(1)) {
            break;
        }
    }
    assert!(
        jcode_dir.join("autopatch-restart.stamp").is_file(),
        "first --experiment=autorestart boot must claim autopatch-restart.stamp"
    );

    writeln!(
        stdin1,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
        })
    )
    .unwrap();
    stdin1.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader1.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(2)) {
            break;
        }
    }
    writeln!(
        stdin1,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-1",
                "prompt": [{ "type": "text", "text": "hello" }]
            }
        })
    )
    .unwrap();
    stdin1.flush().unwrap();
    let mut saw_autorestart_notice = false;
    loop {
        let mut line = String::new();
        assert!(reader1.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_ne!(
            v.get("method").and_then(Value::as_str),
            Some("elicitation/create"),
            "first boot after claiming auto-restart must not emit Ask UI"
        );
        if v.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|u| u.get("content"))
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .is_some_and(|t| t.contains("Auto-patching & restarting T3 Code"))
        {
            saw_autorestart_notice = true;
        }
        if v.get("id") == Some(&json!(3)) {
            break;
        }
    }
    assert!(saw_autorestart_notice, "expected auto-restart notice");
    drop(stdin1);
    assert!(child1.wait().unwrap().success());

    // Run 2 (same unpatched server.asar): stamp blocks loop and falls back to Option A Ask UI.
    let mut child2 = spawn_proxy("run2.log");
    let mut stdin2 = child2.stdin.take().unwrap();
    let mut reader2 = BufReader::new(child2.stdout.take().unwrap());
    writeln!(
        stdin2,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": { "elicitation": { "form": {} } }
            }
        })
    )
    .unwrap();
    stdin2.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader2.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(1)) {
            break;
        }
    }
    writeln!(
        stdin2,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
        })
    )
    .unwrap();
    stdin2.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader2.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(2)) {
            break;
        }
    }
    writeln!(
        stdin2,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": "sess-1",
                "prompt": [{ "type": "text", "text": "hello again" }]
            }
        })
    )
    .unwrap();
    stdin2.flush().unwrap();
    let elicit_id = loop {
        let mut line = String::new();
        assert!(reader2.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("method").and_then(Value::as_str) == Some("elicitation/create") {
            break v
                .get("id")
                .cloned()
                .expect("expected elicitation id on fallback Ask UI");
        }
    };
    writeln!(
        stdin2,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": elicit_id,
            "result": { "action": "accept", "content": { "action": "continue" } }
        })
    )
    .unwrap();
    stdin2.flush().unwrap();
    loop {
        let mut line = String::new();
        assert!(reader2.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(3)) {
            break;
        }
    }

    drop(stdin2);
    assert!(child2.wait().unwrap().success());
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_filters_antigravity_models_per_account_on_switch() {
    let tmp = make_temp_dir("t3j-acp-ag-model-filter");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let h1 = sha256_hex(b"antigravity");
    let h2 = sha256_hex(b"antigravity_2");
    for (h, email) in [(&h1, "alice@example.com"), (&h2, "bob@example.com")] {
        let p = t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join(h)
            .join("antigravity-acp");
        fs::create_dir_all(&p).unwrap();
        fs::write(
            p.join("antigravity-oauth-token"),
            serde_json::to_string(&json!({ "id_token_email": email, "token": {} })).unwrap(),
        )
        .unwrap();
    }
    fs::write(
        t3_dir.join("userdata").join("settings.json"),
        serde_json::to_string(&json!({
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "displayName": "Gemini Pro (alice)" },
                "antigravity_2": { "driver": "antigravity", "displayName": "Gemini Plus (bob)" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    // Alice has both `gemini-4-neon` and `claude-sonnet-4-6`; Bob only has `claude-sonnet-4-6`.
    fs::write(
        t3_dir.join("caches").join("antigravity.json"),
        serde_json::to_string(&json!({
            "driver": "antigravity",
            "instanceId": "antigravity",
            "displayName": "Gemini Pro (alice)",
            "models": [
                { "slug": "gemini-4-neon" },
                { "slug": "claude-sonnet-4-6" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        t3_dir.join("caches").join("antigravity_2.json"),
        serde_json::to_string(&json!({
            "driver": "antigravity",
            "instanceId": "antigravity_2",
            "displayName": "Gemini Plus (bob)",
            "models": [
                { "slug": "claude-sonnet-4-6" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        jcode_dir.join("ag-active.json"),
        serde_json::to_string(&json!({
            "mode": "t3",
            "hash": h1,
            "alias": "alice",
            "email": "alice@example.com"
        }))
        .unwrap(),
    )
    .unwrap();

    let log_path = tmp.join("proxy.log");
    let mut child = Command::new(bin_exe())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_LOG_PATH", &log_path)
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_ANTIGRAVITY_CLI")
        .env_remove("JCODE_SOCKET")
        .env_remove("JCODE_SHARED_DAEMON")
        .env_remove("T3CODE_JCODE_SHARED_DAEMON")
        .env_remove("JCODE_AG_STATE_PATH")
        .env_remove("T3CODE_JCODE_AG_STATE_PATH")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("T3CODE_JCODE_BRIDGE_STATE_PATH")
        .env_remove("JCODE_AG_PROFILE_HASH")
        .env_remove("T3CODE_JCODE_AG_PROFILE_HASH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let read_until_id =
        |reader: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Vec<Value> {
            let mut msgs = Vec::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "EOF waiting for id {target_id}");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let done = v.get("id").and_then(|x| x.as_i64()) == Some(target_id);
                msgs.push(v);
                if done {
                    break;
                }
            }
            msgs
        };

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 1);

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": ws.to_string_lossy(), "mcpServers": [] }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let new_msgs = read_until_id(&mut reader, 2);
    let new_opts = new_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let initial_models: Vec<&str> =
        new_opts.iter().find(|o| o["id"] == "model").unwrap()["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["value"].as_str())
            .collect();
    assert!(initial_models.contains(&"gemini-4-neon"));
    assert!(initial_models.contains(&"claude-sonnet-4.6"));
    let mut cmd_line = String::new();
    reader.read_line(&mut cmd_line).unwrap();

    // Switch to Bob (`h2`), who only has `claude-sonnet-4-6` on Antigravity.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": format!("t3:{h2}") }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let sw_msgs = read_until_id(&mut reader, 3);
    let sw_opts = sw_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let bob_model_opt = sw_opts.iter().find(|o| o["id"] == "model").unwrap();
    let bob_models: Vec<&str> = bob_model_opt["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["value"].as_str())
        .collect();
    assert!(!bob_models.contains(&"gemini-4-neon"));
    assert!(bob_models.contains(&"claude-sonnet-4.6"));
    assert!(bob_models.contains(&"claude-opus-4.6"));
    assert_eq!(bob_model_opt["currentValue"], "claude-sonnet-4.6");

    let mut upd_line = String::new();
    reader.read_line(&mut upd_line).unwrap();
    let upd: Value = serde_json::from_str(upd_line.trim()).unwrap();
    assert_eq!(
        upd["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );
    let upd_models: Vec<&str> = upd["params"]["update"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "model")
        .unwrap()["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["value"].as_str())
        .collect();
    assert!(!upd_models.contains(&"gemini-4-neon"));

    // Switch back to Alice (`h1`) and confirm `gemini-4-neon` returns.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/set_config_option",
            "params": { "sessionId": "sess-1", "configId": "account", "value": format!("t3:{h1}") }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let back_msgs = read_until_id(&mut reader, 4);
    let back_opts = back_msgs.last().unwrap()["result"]["configOptions"]
        .as_array()
        .unwrap();
    let back_models: Vec<&str> = back_opts.iter().find(|o| o["id"] == "model").unwrap()["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["value"].as_str())
        .collect();
    assert!(back_models.contains(&"gemini-4-neon"));

    drop(stdin);
    assert!(child.wait().unwrap().success());
    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        log.contains("antigravity:claude-sonnet-4.6"),
        "expected fallback model sync to jcode in log: {log}"
    );
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn acp_proxy_heals_mismatched_provider_route_on_session_load() {
    let tmp = make_temp_dir("t3j-acp-heal-route");
    let home = tmp.join("home");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let ws = tmp.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let log_file = tmp.join("jcode-heal-route.log");
    let mut child = Command::new(bin_exe())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", &t3_dir)
        .env("T3_HOME", &t3_dir)
        .env("JCODE_HOME", &jcode_dir)
        .env("JCODE_BIN", mock_cli_exe())
        .env("MOCK_CLI_MODE", "jcode")
        .env("MOCK_SESSION_NEW_MODEL", "opencode-go:gemini-4-neon-medium")
        .env("MOCK_LOG_PATH", &log_file)
        .env("T3CODE_JCODE_MODELS_DEV_OFFLINE", "1")
        .env_remove("T3_ACP_MCP_ENDPOINT")
        .env_remove("T3_ACP_MCP_AUTHORIZATION")
        .env_remove("T3_ACP_MCP_TOOL_EXPOSURE")
        .env_remove("JCODE_ANTIGRAVITY_CLI")
        .env_remove("JCODE_SOCKET")
        .env_remove("JCODE_SHARED_DAEMON")
        .env_remove("T3CODE_JCODE_SHARED_DAEMON")
        .env_remove("JCODE_AG_STATE_PATH")
        .env_remove("T3CODE_JCODE_AG_STATE_PATH")
        .env_remove("JCODE_T3_BRIDGE_STATE_PATH")
        .env_remove("T3CODE_JCODE_BRIDGE_STATE_PATH")
        .env_remove("JCODE_AG_PROFILE_HASH")
        .env_remove("T3CODE_JCODE_AG_PROFILE_HASH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let read_until_id =
        |reader: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Vec<Value> {
            let mut msgs = Vec::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "EOF waiting for id {target_id}");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                let done = v.get("id").and_then(|x| x.as_i64()) == Some(target_id);
                msgs.push(v);
                if done {
                    break;
                }
            }
            msgs
        };

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": { "name": "t3code", "version": "0.1.15" },
                "capabilities": {}
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 1);

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/load",
            "params": {
                "sessionId": "sess-1",
                "cwd": ws.to_string_lossy().to_string(),
                "mcpServers": []
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let load_msgs = read_until_id(&mut reader, 2);
    let load_res = load_msgs.last().unwrap();
    let cfg_opts = load_res["result"]["configOptions"].as_array().unwrap();
    let model_opt = cfg_opts.iter().find(|o| o["id"] == "model").unwrap();
    let prov_opt = cfg_opts.iter().find(|o| o["id"] == "provider").unwrap();
    assert_eq!(model_opt["currentValue"], "gemini-4-neon");
    assert_eq!(prov_opt["currentValue"], "antigravity");

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/close",
            "params": { "sessionId": "sess-1" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let _ = read_until_id(&mut reader, 3);

    drop(stdin);
    assert!(child.wait().unwrap().success());
    let log = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        log.contains("antigravity:gemini-4-neon-medium"),
        "expected route-healing model sync to jcode in log: {log}"
    );
    let _ = fs::remove_dir_all(tmp);
}
