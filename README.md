# litterbot-rs

**litterbot-rs** is a Rust port of [pylitterbot](https://github.com/natekspencer/pylitterbot/tree/d5bdcf9bb1566901e7c671b19e808c5e27325736) for Whisker connected devices. It provides the async `litterbot` crate and a standalone `pylitterbot-mcp` server. Both run without Python.

Supported devices include Litter-Robot 3 Connect, Litter-Robot 4, Litter-Robot 5 and 5 Pro, and Feeder-Robot. The client uses Whisker’s unofficial cloud API.

**The MCP server starts read-only.** The [MCP guide](docs/mcp.md) covers restricting the catalog and individually approving changes. Read the [security and migration notes](docs/security.md) before updating an existing integration.

## Build and run

Install a stable Rust toolchain with Cargo, then clone the fork and build the server.

```sh
git clone https://github.com/palpen/litterbot-rs.git
cd litterbot-rs
# Set REVIEWED_COMMIT to the full SHA you reviewed before building.
git checkout --detach "${REVIEWED_COMMIT:?set REVIEWED_COMMIT first}"
cargo build --locked --release --bin pylitterbot-mcp
cargo test --locked
```

To list devices and pets, set `LITTER_ROBOT_USERNAME` and `LITTER_ROBOT_PASSWORD` in your environment and run the read-only example.

```sh
cargo run --locked --example list
```

## Use the library

For a reviewed local checkout alongside your application, add the crate to the application’s Cargo.toml. For Git sources, set Cargo’s [rev](https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#specifying-dependencies-from-git-repositories) to an exact reviewed commit. Commit your application’s own Cargo.lock and build with `--locked`.

```toml
[dependencies]
litterbot = { path = "../litterbot-rs" }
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

For an existing MCP configuration, replace the Python command and its module arguments with the [compiled executable path](#mcp-server). The credential environment variables are unchanged. Check tool discovery and response shapes again, especially for inventory and fleet calls. Existing write integrations require explicit changes.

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

Use the absolute path to the release executable. This example offers just two reads. Inject `LITTER_ROBOT_USERNAME` and `LITTER_ROBOT_PASSWORD` separately through a trusted host secret store.

```json
{
  "mcpServers": {
    "litter-robot": {
      "command": "/absolute/path/to/litterbot-rs/target/release/pylitterbot-mcp",
      "env": {
        "LITTER_ROBOT_READ_TOOLS": "get_robots,get_robot_status"
      }
    }
  }
}
```

Initialization, ping and tool discovery work offline. Without overrides, `tools/list` advertises 13 reads. All 24 writes require explicit permissions and a short-lived approval outside MCP on Unix. Never grant writes when the assistant can edit the approval directory. See the [operator guide](docs/mcp.md) for the approval process, timezones, fleet target lists and response formats.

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

The default build includes camera settings, inventory, playback and browser signaling. Configure independently verified HTTPS origins with `CameraClient::with_media_origins` before requesting playback or downloading clips. None are trusted by default. Streaming checks camera ownership and restricts signaling and relay destinations. See [camera trust boundaries](docs/security.md#camera-and-networking).

Enable the `camera` feature for native WebRTC media reception. It builds the bundled OpenH264 codec with a C/C++ compiler. Run the camera-enabled suite with `cargo test --locked --all-features`.

For native streaming, start a `camera::CameraStream` with the camera client and read negotiated tracks using `next_track()`. `camera::DecodedTrack` exposes H.264 video as RGB pixels and Opus or G.711 audio as PCM samples. The `CameraStream` API documentation includes a complete example.

## Historical benchmarks

These figures describe the specific older revisions below. The current server performs additional validation and discovery. Its default catalog contains fewer tools.

The Rust MCP server used **91% less resident memory** after reading device data and initialized in **5.22 ms** on an Apple M4. With a simulated 50 ms network delay, the median single-device response time fell by **4.6%**, from 55.91 ms to 53.36 ms.

| Median per server process | Python | Rust |
| --- | ---: | ---: |
| Launch to MCP initialization | 348.77 ms | 5.22 ms |
| Idle resident memory | 102.59 MiB | 6.17 MiB |
| Resident memory after device reads | 103.90 MiB | 9.53 MiB |
| Peak resident memory during device tests | 103.90 MiB | 9.63 MiB |

### Request latency and throughput

| Workload | Python median | Rust median | Python calls/s | Rust calls/s |
| --- | ---: | ---: | ---: | ---: |
| MCP ping | 0.313 ms | 0.010 ms | 3,148 | 88,015 |
| List 37 tools | 0.544 ms | 0.148 ms | 1,598 | 4,579 |
| Read one LR5 status | 0.656 ms | 0.179 ms | 1,443 | 4,943 |
| Refresh six robots | 1.478 ms | 0.398 ms | 637 | 2,088 |
| Fetch 100 activity records | 1.110 ms | 0.259 ms | 809 | 2,678 |
| Read one LR5 status with 50 ms added delay | 55.914 ms | 53.360 ms | 18.0 | 18.7 |

### Test conditions

The benchmark compared [pylitterbot at d5bdcf9](https://github.com/natekspencer/pylitterbot/tree/d5bdcf9bb1566901e7c671b19e808c5e27325736) on Python 3.14.5 with MCP 2.3.0 and [litterbot-rs at 43a2208](https://github.com/palpen/litterbot-rs/tree/43a220842cfd36d9a13f4b9c526844bb2631bcae) built in release mode with default features. The Mac had a 10-core Apple M4, 16 GiB of memory and macOS 27.2.1.

- After warmup, the harness alternated server order over 10 paired rounds per configuration and timed 16,500 requests in total. Each server handled one request at a time over stdio. Throughput includes client-side response validation. Latency ends when the client receives the response.
- Startup, idle memory, ping and tool discovery used the unmodified servers. Startup included launching a fresh process with a warm filesystem. Memory figures cover only the MCP server process.
- Device tests used isolated builds with synthetic tokens and the same six robot fixtures served over local HTTP. The delayed test added 50 ms to each status request. Live Whisker sign-in, internet latency, physical commands and camera streaming were outside the benchmark.

## Verification and attribution

The offline suites cover device snapshots, 60 LR4 and LR5 status cases, simulated authentication and cloud requests, WebSocket updates, a local WebRTC peer and MCP subprocesses. The motor timeout expectation now reflects the more conservative readiness policy. No Whisker credentials are needed. The source and test fixtures derived from pylitterbot retain the upstream [MIT license](LICENSE).
