//! Exercise the shipped process through its public stdio transport, without credentials.
use std::{
    io::Write,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

#[test]
fn negotiates_lists_and_validates_through_stdio() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pylitterbot-mcp"))
        .env_remove("LITTER_ROBOT_READ_TOOLS")
        .env_remove("LITTER_ROBOT_WRITE_TOOLS")
        .env_remove("LITTER_ROBOT_APPROVAL_DIR")
        .env_remove("LITTER_ROBOT_TIMEZONE")
        .env_remove("LITTER_ROBOT_USERNAME")
        .env_remove("LITTER_ROBOT_PASSWORD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let messages = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":"list","method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_activity_history","arguments":{"robot":"Kitchen","limit":501}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"set_sleep_mode","arguments":{"robot":"Kitchen","enabled":true}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_robots"}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"unknown"}}),
        json!({"jsonrpc":"2.0","id":7,"method":"ping"}),
    ];
    writeln!(input, "invalid JSON").unwrap();
    for message in messages {
        writeln!(input, "{message}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let messages: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(messages.len(), 8);
    assert_eq!(messages[0]["error"]["code"], -32700);
    assert_eq!(messages[1]["result"]["protocolVersion"], "2025-06-18");
    let tools = messages[2]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 13);
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    let history = tools
        .iter()
        .find(|tool| tool["name"] == "get_activity_history")
        .unwrap();
    assert_eq!(history["inputSchema"]["required"], json!(["robot"]));
    for (index, expected) in [(3, "limit"), (5, "LITTER_ROBOT_USERNAME")] {
        assert_eq!(messages[index]["result"]["isError"], true);
        assert!(
            messages[index]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
    }
    assert_eq!(messages[4]["error"]["code"], -32602); // disabled write, before argument validation
    assert_eq!(messages[6]["error"]["code"], -32602);
    assert_eq!(messages[7]["result"], json!({}));
}

#[test]
fn oversized_frame_is_discarded_and_restricted_read_list_is_enforced() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pylitterbot-mcp"))
        .env_clear()
        .env("LITTER_ROBOT_READ_TOOLS", "get_robots")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", " ".repeat(200_000)).unwrap();
    for body in [
        json!({"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"tools/list","id":2}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":3,"params":{"name":"get_pets"}}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":4,"params":{"name":"give_snack","arguments":{"robot":"1"}}}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":5,"params":{"name":"get_robots"}}),
    ] {
        writeln!(input, "{body}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let messages: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(messages.len(), 6);
    assert_eq!(messages[0]["error"]["code"], -32700);
    let tools = messages[2]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "get_robots");
    for reply in &messages[3..5] {
        assert_eq!(reply["error"]["code"], -32602);
    }
    assert_eq!(messages[5]["result"]["isError"], true);
}

#[cfg(unix)]
#[test]
fn write_opt_in_enforces_individual_tools_and_subordinate_permissions() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pylitterbot-mcp"))
        .env_clear()
        .env("LITTER_ROBOT_READ_TOOLS", "")
        .env(
            "LITTER_ROBOT_WRITE_TOOLS",
            "set_sleep_mode,sync_settings,clean_all_ready",
        )
        .env("LITTER_ROBOT_APPROVAL_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for body in [
        json!({"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"tools/list","id":2}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":3,"params":{"name":"clean_all_ready","arguments":{"targets":["A"]}}}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":4,"params":{"name":"sync_settings","arguments":{"source_robot":"A"}}}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":5,"params":{"name":"set_sleep_mode","arguments":{"robot":"A","enabled":false,"approved":true}}}),
        json!({"jsonrpc":"2.0","method":"tools/call","id":6,"params":{"name":"set_sleep_mode","arguments":{"robot":"A","enabled":true}}}),
    ] {
        writeln!(input, "{body}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let messages: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let tools = messages[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert!(
        tools
            .iter()
            .all(|tool| tool["annotations"]["readOnlyHint"] == false)
    );
    assert_eq!(messages[2]["error"]["code"], -32602);
    for (idx, reason) in [(3, "targets"), (4, "Unknown argument"), (5, "start_time")] {
        assert!(
            messages[idx]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
    }
    fs::remove_dir(dir).unwrap();
}
