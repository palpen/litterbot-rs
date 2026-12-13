//! Exercise the shipped process through its public stdio transport, without credentials.
use std::{
    io::Write,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

#[test]
fn negotiates_lists_and_validates_through_stdio() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pylitterbot-mcp"))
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
    assert_eq!(tools.len(), 37);
    let sleep = tools
        .iter()
        .find(|tool| tool["name"] == "set_sleep_mode")
        .unwrap();
    assert_eq!(
        sleep["inputSchema"]["required"],
        json!(["robot", "enabled"])
    );
    for (index, expected) in [
        (3, "limit"),
        (4, "start_time"),
        (5, "LITTER_ROBOT_USERNAME"),
    ] {
        assert_eq!(messages[index]["result"]["isError"], true);
        assert!(
            messages[index]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
    }
    assert_eq!(messages[6]["error"]["code"], -32602);
    assert_eq!(messages[7]["result"], json!({}));
}
