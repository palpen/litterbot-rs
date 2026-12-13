# Security and migration notes

This is an unofficial cloud client. Tests use synthetic identities and local servers. The client cannot verify how Whisker authorizes a request, how long it retains media or what a physical device does. Verify important actions in the vendor app. Avoid automatic retries after an uncertain result.

## Before updating

- Review the [MCP guide](mcp.md). Start with reads. Plan for the new inventory object, explicit fleet targets and approval step. MCP permissions apply to the stdio server. A Rust application using the library directly controls its own permissions and confirmation flow.
- Use one session per account. Create a new session when switching accounts. Prefer `Account::login` and `Account::from_tokens` over constructing the session manually. After `Session::new(Some(saved))`, await `id_token()` before using synchronous getters. Imported credentials stay private until validation. Keep token dictionaries in a secret store.
- The generic authenticated request helper and HTTP client are private. The previous custom-client constructor has been removed because arbitrary redirect, default-header and TLS policies could violate credential isolation. Match errors by type, including `Error::Status` and `Error::CameraPartial`. The latter includes the count of previously loaded clips and an underlying error.
- LR5 firmware reports `currentFirmware` and unknown update availability. Latest-version and update comparison methods return unsupported on this family. The LR4 comparison path is unchanged.
- The client checks the live model, identity, registration, power, timestamp and sensor fields before sending a cleaning command. The conservative freshness window accepts at most two minutes of age and 30 seconds of clock lead. A model with incomplete or unfamiliar telemetry can be blocked. Check telemetry and clocks before retrying. This check cannot substitute for device protections.
- LR3 scheduling uses the device timezone. If it is missing, select the correct IANA zone with `Robot::set_lr3_timezone` before setting a wall time. Ambiguous and nonexistent local times are rejected. Weekly sync requires matching models, preserves individual weekday settings and checks the readback.
- `Robot::get_food_dispensed_since` is a compatibility helper over the current cache only. Use `Robot::fetch_food_dispensed_since` or the `get_food_dispensed` tool for a fresh interval of up to seven days. The cloud can acknowledge a snack request before the device acts. Check new feeding records before repeating it.
- Inventory refresh replaces missing fields and removes deleted pets after successful list queries. Partial discovery retains previous devices from failed services. Check `Account::discovery_errors`. A GraphQL operation that completes or returns errors now reports an interruption and reconnects the affected family.

## Camera and networking

- Account authentication uses Cognito SRP over TLS. Saved, unexpired identity tokens require a valid RS256 signature from the fixed pool’s HTTPS key endpoint, matching issuer, client, token type, account ID and lifetime. Expiring imports contribute only the refresh grant to Cognito. The application never trusts their account claims. Direct sign-in and refresh responses are obtained from the fixed Cognito endpoint. Signature checks alone cannot detect revocation.
- Only recognized HTTPS origins receive service credentials. Redirects and implicit HTTP retries are disabled. A rejected read may refresh once and retry. Mutations, device commands and stream creation are never automatically replayed on authorization failure. JSON responses are capped at 8 MiB and WebSocket messages at 2 MiB. Keep transport logging off. The pinned WebSocket implementation traces raw requests and frames. The crate enables `log/max_level_debug` to compile out trace records. Cargo unifies logging features across the consuming application, so this also suppresses its `log` trace records and can conflict with other compile-time logging caps.
- The shared app keys distributed in the source do not provide account authorization. Never store user secrets in code, sample files, CI logs, shell history or issue reports. Device IDs, visit and weight data, account claims, raw response objects, signed playback links and TURN credentials are sensitive. The LR4 subscription handshake and the camera protocol include credentials in URLs. Do not log URLs or forward them to analytics.
- The camera service receives the account bearer token for session creation at `watford.ienso-dev.com`. Ownership must be affirmatively validated first. Signaling accepts only the expected WSS path, current credentials and approved vendor relay addresses. The previous external STUN fallback is removed. A new vendor origin or relay requires verification and an explicit policy update. Failure to establish a session should be surfaced to the user.
- The default build still supports camera controls. A microphone change requires matching reported settings. Missing or failed readback is unknown. Treat a pending setting separately from confirmed state and show the last verification time. Fetching inventory or audio settings does not initiate streaming.
- For playback, explicitly configure every expected HLS and MP4 origin using `camera.with_media_origins(&["https://cdn.example"])?.get_video_playback(clip_id).await?`. Replace the example with independently confirmed, exact HTTPS origins. Do not populate the list from a service response. Only share signed playback cookies with the intended trusted origin. Downloads use a separate client without account headers or redirects. The limits are 50 inventory pages, 128 chunks and 128 MiB per downloaded clip. Use a private trusted directory. Existing paths are never overwritten. On Unix, files are created with mode 0600. Use private ACLs on other systems.

## Dependency policy

The lockfile uses WebRTC and DTLS 0.17.3, which resolve `crypto-bigint` to 0.7.12, above the [RustSec recommended minimum](https://rustsec.org/advisories/RUSTSEC-2026-0387.html). This upgrade also removes the unmaintained bincode dependency. Keep the optional camera feature disabled when unused.

The dependency check reads the complete `cargo audit --json` report without suppressing advisories. The following entries remain visible and require review on changes.

- [RUSTSEC-2026-0620](https://rustsec.org/advisories/RUSTSEC-2026-0620.html) flags `curve25519-dalek` 4.1.3 by version. The advisory explicitly excludes X25519-only multiplication. The only consumer is `x25519-dalek` through DTLS in the camera stack. The [CI check](../scripts/check_dependencies.py) validates exact versions, registry sources and exclusive parent relationships. A changed graph requires a new assessment. Upgrade through a compatible upstream DTLS release when available.
- [chrono](https://rustsec.org/advisories/RUSTSEC-2026-0543.html), [chrono-tz](https://rustsec.org/advisories/RUSTSEC-2026-0555.html) and [pin-utils](https://rustsec.org/advisories/RUSTSEC-2026-0441.html) have maintenance notices. The public Rust API exposes chrono types and Cognito SRP also depends on chrono. Plan an API migration to maintained date and timezone types together with SRP dependency updates. Carry forward the DST, sleep-window and recurring feeding tests. Track pin-utils through WebRTC’s nix dependency. No notice is treated as evidence of an active compromise.

Run the following checks with stable Rust, Clippy and rustfmt. The local mock servers require loopback sockets. The dependency policy additionally uses Python 3.11+ and cargo-audit 0.23.0 in CI. Neither is required by the runtime.

```sh
cargo fmt --all --check
cargo fetch --locked
cargo test --offline --locked
cargo test --offline --locked --all-features
cargo clippy --offline --locked --all-targets --all-features -- -D warnings
python3 scripts/check_dependencies.py
```
