use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

fn append_log(log_path: Option<&str>, line: &str) {
    if let Some(p) = log_path
        && let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(p)
    {
        let _ = writeln!(f, "{line}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = std::env::var("MOCK_CLI_MODE").unwrap_or_default();
    let log_path = std::env::var("MOCK_LOG_PATH").ok();

    append_log(
        log_path.as_deref(),
        &serde_json::to_string(&json!({ "mode": mode, "args": args })).unwrap_or_default(),
    );

    if mode == "stdio_mcp" {
        run_mock_stdio_mcp();
        return;
    }

    if mode == "agy" {
        run_mock_agy(&args, log_path.as_deref());
        return;
    }

    run_mock_jcode(&args, log_path.as_deref());
}

fn run_mock_stdio_mcp() {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut stdout = std::io::stdout().lock();
    let mut line = String::new();
    while let Ok(n) = reader.read_line(&mut line) {
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && let Ok(msg) = serde_json::from_str::<Value>(trimmed)
        {
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
            if method == "initialize" {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "mock-stdio-mcp", "version": "1.0.0" }
                        }
                    })
                );
            } else if method == "tools/list" {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{ "name": "ping_tool", "description": "Mock stdio ping" }]
                        }
                    })
                );
            } else if method == "tools/call" {
                let tool = msg
                    .get("params")
                    .and_then(|p| p.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("stdio:{tool}") }]
                        }
                    })
                );
            }
            let _ = stdout.flush();
        }
        line.clear();
    }
}

fn run_mock_agy(args: &[String], log_path: Option<&str>) {
    append_log(
        log_path,
        &serde_json::to_string(&json!({
            "agy_env": {
                "GEMINI_HOME": std::env::var("GEMINI_HOME").ok(),
                "GEMINI_API_KEY": std::env::var("GEMINI_API_KEY").ok(),
                "SSH_CONNECTION": std::env::var("SSH_CONNECTION").ok(),
                "T3CODE_THREAD_ID": std::env::var("T3CODE_THREAD_ID").ok(),
            }
        }))
        .unwrap_or_default(),
    );

    if args.first().map(String::as_str) == Some("usage") {
        let out = json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini",
                            "buckets": [
                                { "id": "gemini-5h", "name": "Gemini 5h", "window": "5h", "remaining_fraction": 0.8 }
                            ]
                        },
                        {
                            "name": "Claude/GPT",
                            "buckets": [
                                { "id": "3p-5h", "name": "Claude/GPT 5h", "window": "5h", "remaining_fraction": 0.5 }
                            ]
                        }
                    ]
                }
            }
        });
        println!("{out}");
        return;
    }

    if args.iter().any(|a| a == "--version") {
        println!("agy mock 1.5.22");
        return;
    }

    if args
        .iter()
        .any(|a| matches!(a.as_str(), "--help" | "-h" | "--login"))
    {
        println!("agy mock ok");
        return;
    }

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut stdout = std::io::stdout().lock();
    let mut line = String::new();
    while let Ok(n) = reader.read_line(&mut line) {
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && let Ok(msg) = serde_json::from_str::<Value>(trimmed)
        {
            append_log(log_path, &format!("AGY_IN:{trimmed}"));
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(
                method,
                "session/new" | "session/load" | "session/resume" | "session/fork"
            ) {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "sessionId": "agy-sess-1", "echoMcp": msg["params"]["mcpServers"] }
                    })
                );
                let _ = stdout.flush();
            }
        }
        line.clear();
    }
}

fn run_mock_jcode(args: &[String], log_path: Option<&str>) {
    if args.first().map(String::as_str) == Some("--version") {
        println!("jcode 1.4.9");
        return;
    }

    if args.windows(2).any(|w| w == ["provider", "list"]) {
        println!(
            "{}",
            json!({
                "providers": [
                    { "id": "antigravity", "display_name": "Antigravity", "auth_kind": "OAuth", "aliases": ["ag"] },
                    { "id": "claude", "display_name": "Claude", "auth_kind": "OAuth", "aliases": ["anthropic"] },
                    { "id": "openai", "display_name": "OpenAI", "auth_kind": "OAuth", "aliases": ["gpt"] },
                    { "id": "copilot", "display_name": "Copilot", "auth_kind": "device code", "aliases": ["github"] },
                    { "id": "zai", "display_name": "Z.AI", "auth_kind": "API key", "aliases": ["z.ai"] }
                ]
            })
        );
        return;
    }

    if args.windows(2).any(|w| w == ["model", "list"]) {
        println!(
            "{}",
            json!({
                "routes": [
                    { "provider": "antigravity", "model": "gemini-4-neon-medium", "available": true },
                    { "provider": "antigravity", "model": "gemini-4-neon-high", "available": true },
                    { "provider": "antigravity", "model": "claude-sonnet-4.6", "available": true },
                    { "provider": "claude", "model": "claude-opus-4.6", "available": true },
                    { "provider": "claude", "model": "claude-haiku-4.5", "available": true },
                    { "provider": "copilot", "model": "claude-sonnet-4.6", "available": true },
                    { "provider": "openai", "model": "gpt-5.6-luna", "available": true },
                    { "provider": "openai", "model": "gpt-5.4", "available": true },
                    { "provider": "zai", "model": "glm-5", "available": true },
                    { "provider": "antigravity", "model": "tab_complete", "available": true }
                ]
            })
        );
        return;
    }

    if args.windows(2).any(|w| w == ["auth", "status"]) {
        if args.iter().any(|a| a == "--json") {
            println!(
                "{}",
                json!({
                    "providers": [
                        { "id": "antigravity", "auth_kind": "OAuth" },
                        { "id": "openai", "auth_kind": "OAuth" }
                    ]
                })
            );
        } else {
            println!("antigravity\tauthenticated");
        }
        return;
    }

    if args.first().map(String::as_str) == Some("usage") {
        println!(
            "OpenAI\n------\n5h window: ████░░░░░░ 40%\n\nAntigravity\n-----------\n5h: ░░░░░░░░░░ 0%"
        );
        return;
    }

    if args.first().map(String::as_str) == Some("mcp") {
        println!("t3-code  stdio");
        return;
    }

    // serve daemon mode: sleep until killed
    if args.iter().any(|a| a == "serve") {
        if let Some(sock_pos) = args.iter().position(|a| a == "--socket")
            && let Some(sock) = args.get(sock_pos + 1)
        {
            let _ = fs::write(PathBuf::from(sock), "mock-sock");
        }
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }

    if args.first().map(String::as_str) == Some("acp") {
        let stdin = std::io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        let mut stdout = std::io::stdout().lock();
        let mut line = String::new();
        let mut broken_pipe_sent = false;
        let mut session_not_found_sent = false;

        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 {
                break;
            }
            let trimmed = line.trim();
            if !trimmed.is_empty()
                && let Ok(msg) = serde_json::from_str::<Value>(trimmed)
            {
                append_log(log_path, &format!("ACP_IN:{trimmed}"));
                let id = msg.get("id").cloned().unwrap_or(Value::Null);
                let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                match method {
                    "initialize" => {
                        let _ = writeln!(
                            stdout,
                            "{}",
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "agentInfo": { "name": "jcode", "version": "1.4.9" },
                                    "agentCapabilities": { "loadSession": true }
                                }
                            })
                        );
                    }
                    "session/new" => {
                        let initial_model = std::env::var("MOCK_SESSION_NEW_MODEL")
                            .unwrap_or_else(|_| "antigravity:gemini-4-neon-medium".to_string());
                        let _ = writeln!(
                            stdout,
                            "{}",
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "sessionId": "sess-1",
                                    "configOptions": [
                                        {
                                            "id": "model",
                                            "name": "Model",
                                            "category": "model",
                                            "type": "select",
                                            "currentValue": initial_model,
                                            "options": []
                                        },
                                        {
                                            "id": "reasoning_effort",
                                            "name": "Reasoning Effort",
                                            "category": "thought_level",
                                            "type": "select",
                                            "currentValue": "medium",
                                            "options": [
                                                { "value": "low", "name": "Low" },
                                                { "value": "medium", "name": "Medium" },
                                                { "value": "high", "name": "High" }
                                            ]
                                        }
                                    ],
                                    "models": {
                                        "currentModelId": initial_model,
                                        "availableModels": []
                                    }
                                }
                            })
                        );
                        let _ = writeln!(
                            stdout,
                            "{}",
                            json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-1",
                                    "update": {
                                        "sessionUpdate": "available_commands_update",
                                        "availableCommands": [
                                            { "name": "brainstorming", "description": "Brainstorm" },
                                            { "name": "compact", "description": "Compact context" }
                                        ]
                                    }
                                }
                            })
                        );
                    }
                    "session/fork" | "session/resume" | "session/load" => {
                        let requested_sid = msg
                            .get("params")
                            .and_then(|p| p.get("sessionId"))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty());
                        let sid = if method == "session/fork" {
                            "sess-fork-1"
                        } else {
                            requested_sid.unwrap_or("sess-1")
                        };
                        let initial_model = std::env::var("MOCK_SESSION_NEW_MODEL")
                            .unwrap_or_else(|_| "antigravity:gemini-4-neon-medium".to_string());
                        let _ = writeln!(
                            stdout,
                            "{}",
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "sessionId": sid,
                                    "configOptions": [{
                                        "id": "model",
                                        "name": "Model",
                                        "category": "model",
                                        "type": "select",
                                        "currentValue": initial_model,
                                        "options": []
                                    }]
                                }
                            })
                        );
                    }
                    "session/close" => {
                        let _ = writeln!(
                            stdout,
                            "{}",
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            })
                        );
                    }
                    "session/set_reasoning_effort" => {
                        let val = msg["params"]["effort"]
                            .as_str()
                            .or_else(|| msg["params"]["reasoningEffort"].as_str())
                            .unwrap_or("");
                        if val == "unsupported_val" {
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": {
                                        "code": -32000,
                                        "message": "Reasoning effort is only supported for OpenAI, Anthropic, Antigravity, and compatible reasoning models"
                                    }
                                })
                            );
                        } else {
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "configOptions": [{
                                            "id": "reasoning_effort",
                                            "name": "Reasoning Effort",
                                            "category": "thought_level",
                                            "type": "select",
                                            "currentValue": val,
                                            "options": []
                                        }]
                                    }
                                })
                            );
                        }
                    }
                    "session/set_config_option" => {
                        let cfg_id = msg["params"]["configId"].as_str().unwrap_or("");
                        let val = msg["params"]["value"].as_str().unwrap_or("");
                        if cfg_id == "reasoning_effort" && val == "unsupported_val" {
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": -32000, "message": "reasoning_effort is not supported for this model" }
                                })
                            );
                        } else {
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "configOptions": [{
                                            "id": "model",
                                            "name": "Model",
                                            "category": "model",
                                            "type": "select",
                                            "currentValue": val,
                                            "options": []
                                        }]
                                    }
                                })
                            );
                        }
                    }
                    "session/prompt" => {
                        let prompt_txt = msg["params"]["prompt"][0]["text"].as_str().unwrap_or("");
                        if prompt_txt.contains("TRIGGER_BROKEN_PIPE") && !broken_pipe_sent {
                            broken_pipe_sent = true;
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": -32000, "message": "ACP subprocess closed stdout (broken pipe)" }
                                })
                            );
                        } else if prompt_txt.contains("TRIGGER_SESSION_NOT_FOUND")
                            && !session_not_found_sent
                        {
                            session_not_found_sent = true;
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": {
                                        "code": -32000,
                                        "message": "Restore Antigravity ACP conversation with session/load. Existing context was preserved, no new prompt was sent: ACP session/load failed: Session not found: cb1a89af-7dd5-438f-aeb9-f3e41303687a (code -32002). Check agy authentication and configuration"
                                    }
                                })
                            );
                        } else {
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": "sess-1",
                                        "update": {
                                            "sessionUpdate": "tool_call",
                                            "toolCallId": "todo-1",
                                            "title": "Updating plan",
                                            "status": "completed",
                                            "rawInput": {
                                                "plan": { "title": "Rust Migration" },
                                                "todos": [
                                                    { "content": "Build binary", "status": "completed", "priority": "high" },
                                                    { "content": "Run tests", "status": "in_progress" }
                                                ]
                                            },
                                            "content": [{ "type": "text", "text": "ok" }]
                                        }
                                    }
                                })
                            );
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": "sess-1",
                                        "update": {
                                            "sessionUpdate": "usage_update",
                                            "used": 100
                                        }
                                    }
                                })
                            );
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": "sess-1",
                                        "update": {
                                            "sessionUpdate": "usage_update",
                                            "used": 350
                                        }
                                    }
                                })
                            );
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": "sess-1",
                                        "update": {
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": format!("ECHO:{prompt_txt}") }
                                        }
                                    }
                                })
                            );
                            let _ = writeln!(
                                stdout,
                                "{}",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "stopReason": "end_turn",
                                        "usage": { "inputTokens": 1200, "outputTokens": 45, "cachedReadTokens": 800 }
                                    }
                                })
                            );
                        }
                    }
                    _ => {}
                }
                let _ = stdout.flush();
            }
            line.clear();
        }
    }
}
