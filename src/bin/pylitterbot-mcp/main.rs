//! MCP stdio entry point. Each line on standard output is one JSON-RPC message.
mod catalog;
mod compound;
mod policy;
mod tools;
mod writes;

use std::io::{self, BufRead, Read, Write};

use catalog::TOOLS;
use litterbot::Account;
use serde_json::{Value, json};

const VERSION: &str = "2025-11-25";
const ENVELOPE_VERSION: &str = "2026-07-28";
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

fn server_info() -> Value {
    json!({"name":"litter-robot","version":env!("CARGO_PKG_VERSION")})
}

/// The Python SDK renders list results as separate text blocks. New clients can
/// also consume the entire result through structuredContent.
fn tool_result(data: Value, structured: bool) -> Value {
    fn text(value: &Value) -> Value {
        let text = value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| serde_json::to_string_pretty(value).expect("JSON value"));
        json!({"type":"text","text":text})
    }
    let content = match &data {
        Value::Array(rows) => rows.iter().map(text).collect(),
        Value::Null => Vec::new(),
        value => vec![text(value)],
    };
    let mut result = json!({"content":content,"isError":false});
    if structured {
        result["structuredContent"] = if data.is_object() {
            data
        } else {
            json!({"result":data})
        };
    }
    result
}

#[derive(Default)]
struct Server {
    account: Option<Account>,
    version: Option<String>,
    policy: policy::Policy,
    lr3_timezone: Option<chrono_tz::Tz>,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

impl Server {
    async fn connect(&mut self) -> Result<(), String> {
        if self.account.is_none() {
            let credential = |key| {
                std::env::var(key)
                    .ok()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("The {key} environment variable is required."))
            };
            let username = credential("LITTER_ROBOT_USERNAME")?;
            let password = credential("LITTER_ROBOT_PASSWORD")?;
            let account = Account::login(&username, &password).await.map_err(|_| {
                "Failed to connect to Litter-Robot account. Check credentials.".to_owned()
            })?;
            self.account = Some(account);
        }
        Ok(())
    }

    async fn reply(&mut self, message: Value) -> Option<Value> {
        let id = &message["id"];
        if message["jsonrpc"] != "2.0"
            || !message["method"].is_string()
            || (message.get("id").is_some() && !(id.is_number() || id.is_string()))
        {
            return Some(error(&Value::Null, -32600, "Invalid JSON-RPC request."));
        }
        // Notifications have no result and must never be interpreted as a tools/call request.
        message.get("id")?;
        let method = message["method"].as_str().unwrap();
        let params = &message["params"];
        let meta = &params["_meta"];
        let envelope = self.version.as_deref() == Some(ENVELOPE_VERSION)
            || meta.get(VERSION_KEY).is_some()
            || method == "server/discover";
        if envelope {
            if self
                .version
                .as_deref()
                .is_some_and(|v| v != ENVELOPE_VERSION)
            {
                return Some(error(
                    id,
                    -32600,
                    "The initialized session uses the handshake protocol.",
                ));
            }
            if method == "initialize" {
                let mut response = error(
                    id,
                    -32022,
                    "This connection uses per-request protocol negotiation.",
                );
                response["error"]["data"] =
                    json!({"supported":[ENVELOPE_VERSION],"requested":params["protocolVersion"]});
                return Some(response);
            }
            if !meta[CLIENT_CAPABILITIES].is_object() || !meta[VERSION_KEY].is_string() {
                return Some(error(
                    id,
                    -32602,
                    "Missing protocol version or client capabilities in params._meta.",
                ));
            }
            if meta[VERSION_KEY] != ENVELOPE_VERSION {
                let mut response = error(id, -32022, "Unsupported envelope protocol version.");
                response["error"]["data"] =
                    json!({"supported":[ENVELOPE_VERSION],"requested":meta[VERSION_KEY]});
                return Some(response);
            }
            self.version = Some(ENVELOPE_VERSION.to_owned());
        }
        let structured = matches!(
            self.version.as_deref(),
            Some(ENVELOPE_VERSION | VERSION | "2025-06-18")
        );
        let mut result = match method {
            "server/discover" => {
                json!({"supportedVersions":[ENVELOPE_VERSION],"capabilities":{"tools":{}}})
            }
            "initialize" => {
                let Some(requested) = params["protocolVersion"].as_str() else {
                    return Some(error(id, -32602, "Missing protocolVersion."));
                };
                let version = match requested {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | VERSION => requested,
                    _ => VERSION,
                };
                self.version = Some(version.to_owned());
                json!({"protocolVersion":version,"capabilities":{"tools":{}},
                    "serverInfo":server_info()})
            }
            "ping" => json!({}),
            _ if self.version.is_none() => {
                return Some(error(id, -32002, "Initialize the MCP session first."));
            }
            "tools/list" => {
                json!({"tools":TOOLS.iter().filter(|t|self.policy.allows(t)).map(|tool|tool.descriptor(structured)).collect::<Vec<_>>()})
            }
            "tools/call" => {
                let Some(tool) = TOOLS
                    .iter()
                    .find(|t| Some(t.name) == params["name"].as_str() && self.policy.allows(t))
                else {
                    return Some(error(id, -32602, "Unknown tool name."));
                };
                let outcome = match tool.arguments(params.get("arguments")) {
                    Err(e) => Err(e),
                    Ok(arguments) => match self.connect().await {
                        Ok(()) => {
                            tools::run(
                                self.account.as_mut().expect("connected"),
                                tool,
                                arguments,
                                &mut self.policy,
                                self.lr3_timezone,
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    },
                };
                match outcome {
                    Ok(data) => tool_result(data, structured),
                    Err(message) => {
                        json!({"content":[{"type":"text","text":format!("Error executing tool {}: {message}",tool.name)}],"isError":true})
                    }
                }
            }
            _ => return Some(error(id, -32601, "Method not found.")),
        };
        if envelope {
            if matches!(method, "server/discover" | "tools/list") {
                result["ttlMs"] = json!(0);
                result["cacheScope"] = json!("private");
            }
            result["resultType"] = json!("complete");
            result["_meta"] = json!({(SERVER_INFO):server_info()});
        }
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

const MAX_FRAME: usize = 64 * 1024;

fn read_frame(input: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<bool> {
    bytes.clear();
    let n = input
        .by_ref()
        .take(MAX_FRAME as u64 + 1)
        .read_until(b'\n', bytes)?;
    if n > MAX_FRAME {
        if bytes.last() != Some(&b'\n') {
            input.skip_until(b'\n')?;
        }
        bytes.clear(); // a single parse error, then resume on the next line
    }
    Ok(n != 0)
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut server = Server {
        policy: policy::Policy::from_env()?,
        lr3_timezone: std::env::var_os("LITTER_ROBOT_TIMEZONE")
            .map(|name| {
                name.to_str()
                    .and_then(|zone| zone.parse().ok())
                    .ok_or_else(|| io::Error::other("Invalid LITTER_ROBOT_TIMEZONE."))
            })
            .transpose()?,
        ..Server::default()
    };
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    while read_frame(&mut input, &mut line)? {
        let reply = match serde_json::from_slice(&line) {
            Ok(request) => server.reply(request).await,
            Err(_) => Some(error(&Value::Null, -32700, "Invalid JSON.")),
        };
        if let Some(response) = reply {
            serde_json::to_writer(&mut stdout, &response)?;
            writeln!(stdout)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::resolve;
    use litterbot::{Family, Robot, Session};

    #[tokio::test]
    async fn cached_status_marks_unavailable_families() {
        // An unconnected session fails before sending HTTP. Exercise the stale-snapshot path.
        let mut account = Account::new(Session::new(None).unwrap());
        account.robots.push(
            Robot::new(
                Family::LitterRobot3,
                json!({
                    "litterRobotSerial":"CTRL-01","litterRobotNickname":"Straße","litterRobotId":8,
                    "unitStatus":"RDY","isConnected":true
                }),
            )
            .unwrap(),
        );
        assert_eq!(resolve(&account, "strasse").unwrap(), 0);
        let mut server = Server {
            account: Some(account),
            version: Some(VERSION.into()),
            ..Server::default()
        };
        let reply = server.reply(json!({"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"get_robots"}})).await.unwrap();
        assert_eq!(reply["result"]["isError"], false);
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["partial"], true);
        let robot = &data["robots"][0];
        assert_eq!(robot["name"], "Straße");
        assert_eq!(robot["refresh_stale"], true);
        assert!(robot.get("panel_lock_enabled").is_none());
    }

    #[tokio::test]
    async fn serves_stateless_discovery_and_legacy_text_results() {
        let mut server = Server::default();
        let meta = json!({(VERSION_KEY):ENVELOPE_VERSION,(CLIENT_CAPABILITIES):{}});
        for method in ["server/discover", "tools/list"] {
            let reply = server
                .reply(json!({"jsonrpc":"2.0","id":1,"method":method,"params":{"_meta":meta}}))
                .await
                .unwrap();
            let result = &reply["result"];
            assert_eq!(result["resultType"], "complete");
            assert_eq!(result["_meta"][SERVER_INFO]["name"], "litter-robot");
            assert_eq!(result["cacheScope"], "private");
            assert_eq!(result["ttlMs"], 0);
            if method == "server/discover" {
                assert_eq!(result["supportedVersions"], json!([ENVELOPE_VERSION]));
            }
        }
        let invalid = server
            .reply(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .await
            .unwrap();
        assert_eq!(invalid["error"]["code"], -32602);
        let summaries = json!([{"name":"Basement"},{"name":"Kitchen"}]);
        let legacy = tool_result(summaries.clone(), false);
        assert_eq!(legacy["content"].as_array().unwrap().len(), 2);
        assert!(legacy.get("structuredContent").is_none());
        assert_eq!(
            serde_json::from_str::<Value>(legacy["content"][1]["text"].as_str().unwrap()).unwrap(),
            summaries[1]
        );
        let modern = tool_result(summaries.clone(), true);
        assert_eq!(modern["structuredContent"]["result"], summaries);
        assert_eq!(tool_result(json!([]), false)["content"], json!([]));
    }

    #[tokio::test]
    async fn every_write_is_rejected_before_validation_or_login() {
        let mut server = Server {
            version: Some(VERSION.into()),
            ..Server::default()
        };
        let mut count = 0;
        for tool in TOOLS.iter().filter(|t| !t.read_only()) {
            count += 1;
            let request =
                json!({"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":tool.name}});
            let reply = server.reply(request).await.unwrap();
            assert_eq!(reply["error"]["code"], -32602, "{}", tool.name);
        }
        assert_eq!(count, 24);
        assert!(server.account.is_none());
    }

    #[test]
    fn defaults_match_the_upstream_tools() {
        let tool = |name: &str| TOOLS.iter().find(|t| t.name == name).unwrap();
        assert_eq!(tool("household_digest").arguments(None).unwrap()["days"], 7);
        assert_eq!(
            tool("get_insight")
                .arguments(Some(&json!({"robot":"One"})))
                .unwrap()["days"],
            30
        );
        let args = tool("set_sleep_mode")
            .arguments(Some(
                &json!({"robot":"One","enabled":false,"wake_time":null}),
            ))
            .unwrap();
        assert!(args.get("wake_time").is_none());
    }
}
