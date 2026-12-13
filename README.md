# litterbot-rs

**litterbot-rs** is a Rust port of [pylitterbot](https://github.com/natekspencer/pylitterbot/tree/d5bdcf9bb1566901e7c671b19e808c5e27325736) for Whisker connected devices. It provides the async `litterbot` crate and a standalone `pylitterbot-mcp` server. Both run without Python.

Supported devices include Litter-Robot 3 Connect, Litter-Robot 4, Litter-Robot 5 and 5 Pro, and Feeder-Robot. The client uses Whisker’s unofficial cloud API.

## Build and run

Install a stable Rust toolchain with Cargo, then clone the fork and build the server.

```sh
git clone https://github.com/palpen/litterbot-rs.git
cd litterbot-rs
cargo build --locked --release --bin pylitterbot-mcp
cargo test --locked
```

To list devices and pets, set `LITTER_ROBOT_USERNAME` and `LITTER_ROBOT_PASSWORD` in your environment and run the read-only example.

```sh
cargo run --locked --example list
```

## Use the library

Add the crate to your application’s `Cargo.toml`.

```toml
[dependencies]
litterbot = { git = "https://github.com/palpen/litterbot-rs.git" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use litterbot::{Account, Family};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut account = Account::login(
        &std::env::var("LITTER_ROBOT_USERNAME")?,
        &std::env::var("LITTER_ROBOT_PASSWORD")?,
    ).await?;
    account.load_families(&[Family::LitterRobot4, Family::LitterRobot5]).await?;
    for robot in &account.robots {
        println!("{}: {}", robot.name(), robot.status_text());
    }
    Ok(())
}
```

## Migrating from pylitterbot

For an existing MCP configuration, replace the Python command and its module arguments with the [compiled executable path](#mcp-server). Keep the same credential environment variables and tool names.

For library users, the Rust client separates sign-in from discovery. Robot methods take a shared session, and subscriptions deliver updates through an async receiver.

| Python entry point | Rust equivalent |
| --- | --- |
| `Account.connect(..., load_robots=True)` | `Account::login(...).await?`, then `account.load_robots().await?` |
| Saved token dictionary and update callback | Deserialize `Tokens`, call `Account::from_tokens`, and observe changes with `session.subscribe_tokens()` |
| `account.get_robots(LitterRobot4)` | `account.get_robots(Family::LitterRobot4)` |
| Robot properties | `robot.status()` for normalized telemetry, `robot.data` for the cloud snapshot |
| `robot.start_cleaning()` | `robot.start_cleaning(&account.session).await?` |
| `robot.get_activity_history(...)` | `robot.get_activity_history(&account.session, limit).await?` |
| `account.load_pets()` | `account.load_pets().await?`, then read `account.pets` |
| `subscribe_for_updates=True` | `account.subscribe()`, receive events and apply them to the account |
| `account.disconnect()` | Drop the account and its session handles. Drop the subscription or await `subscription.close()` to stop its workers. |

Discovery queries the selected families concurrently. A family whose service fails retains its previously loaded devices. Inspect `account.discovery_errors` for partial failures. Session clones share the authenticated HTTP client and token refresh lock. Commands, history and model-specific settings are also available through `Robot::execute`. Use `cargo doc --open` to browse the public API.

To follow state changes after discovery, keep the subscription alive while receiving events.

```rust
async fn monitor(mut account: litterbot::Account) -> litterbot::Result<()> {
    let mut updates = account.subscribe();
    while let Some(event) = updates.recv().await {
        match event {
            Ok(update) => {
                if let Some(robot) = account.apply_update(update)? {
                    println!("{}: {}", robot.name(), robot.status());
                }
            }
            Err(error) => eprintln!("Update interrupted: {error}"),
        }
    }
    Ok(())
}
```

Each subscription uses a shared WebSocket per LR3, LR4 or feeder family and polls each LR5 every 30 seconds. Workers reconnect after a dropped connection. A subscription follows the devices present when it was created.

## MCP server

Build the server once, then point your MCP host at the absolute path to the executable. The command name and credential variables match the Python service.

```json
{
  "mcpServers": {
    "litter-robot": {
      "command": "/absolute/path/to/litterbot-rs/target/release/pylitterbot-mcp",
      "env": {
        "LITTER_ROBOT_USERNAME": "your@email.example",
        "LITTER_ROBOT_PASSWORD": "your-password"
      }
    }
  }
}
```

The server authenticates when a tool first needs an account. Initialization, ping, and tool discovery work offline. Use `tools/list` to retrieve the 37 tool names and their input schemas, including status, settings, pet visits, activity history, fleet cleaning and household reports.

## LR5 Pro camera

Use `robot.camera_client(&account.session)?` to access camera settings, front/globe view, recorded clips, playback and browser WebRTC signaling. Clip pagination defaults to the robot’s timezone when the client comes from its robot.

```rust
async fn clips(robot: &litterbot::Robot, session: &litterbot::Session) -> litterbot::Result<()> {
    if robot.has_camera() {
        let camera = robot.camera_client(session)?;
        for clip in camera.get_videos(None, Some(5), robot.timezone(), 50).await? {
            println!("{}", clip.id);
        }
    }
    Ok(())
}
```

Enable the `camera` feature for native WebRTC media reception. It builds the bundled OpenH264 codec with a C/C++ compiler. Run the camera-enabled suite with `cargo test --locked --all-features`.

For native streaming, start a `camera::CameraStream` with the camera client and read negotiated tracks using `next_track()`. `camera::DecodedTrack` exposes H.264 video as RGB pixels and Opus or G.711 audio as PCM samples. The `CameraStream` API documentation includes a complete example.

## Verification and attribution

The test suite includes six Python-derived device snapshots, 60 LR4 and LR5 status cases, simulated cloud requests and WebSocket updates, a local WebRTC peer, and a subprocess test of the MCP server. It can run without Whisker credentials. The source and test fixtures derived from pylitterbot retain the upstream [MIT license](LICENSE).
