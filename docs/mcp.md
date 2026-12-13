# Running the MCP server

`pylitterbot-mcp` speaks JSON-RPC over the host’s standard input and output. One process uses one account. Initialize it and call `tools/list` to see the active catalog. The server reads credentials on first account use. Provide `LITTER_ROBOT_USERNAME` and `LITTER_ROBOT_PASSWORD` through the host's secret injection mechanism. Keep them out of configuration files, transcripts and shell history.

## Start with reads

All 13 read tools are enabled by default. All 24 tools that change data or device state are disabled. To offer only inventory and status, pass this environment variable to the server.

```text
LITTER_ROBOT_READ_TOOLS=get_robots,get_robot_status
```

An explicitly empty list disables all read tools. A missing variable enables all reads. Lists use exact comma-separated tool names. Invalid entries, wrong categories and wildcards fail at startup. Both discovery and dispatch enforce the same policy. These settings limit tools, not data fields. Reports can include data also exposed by other tools. Device IDs, schedules, household activity and pet data can reach your host and its logs. Treat names and cloud strings as untrusted content. Keep the process, executable, environment and host configuration under trusted control.

- `get_robots` returns an object with `robots`, `partial` and `discovery_errors`. The server rediscovers devices on each device tool call. Check `partial` even if the list is empty. Each device has `refresh_stale`. A retained device from a failed family is stale. A fresh inventory does not guarantee current sensor readings. Other device tools require complete discovery.
- `get_robot_status` returns one summary. Camera audio may be `null` when verification is unavailable. Check `camera_audio_verified_at` and `camera_audio_pending`. An audio settings read does not start a stream. Camera and privacy changes require separate write permissions.
- Use exact IDs. Lookup considers names only when no ID matches, and rejects ambiguous names or IDs. LR5 IDs are serial numbers.
- `get_pets` and `get_activity_history` return arrays under `result` in structured output. Pet summaries are fetched only for tools that need them. LR5 visit records include `event_id` and `pet_id` when supplied by the service. `pet_usage_report` counts only identifiable visits within the latest 100 activity rows per LR5, with coverage, unassigned counts and errors.
- `get_food_dispensed` accepts 1–168 hours and returns coverage timestamps. `maintenance_forecast` returns `forecasts` with nullable estimates and per-device errors. Unsupported analytics make the household total unknown. `fleet_overview` distinguishes healthy, unknown and attention-needed devices.
- Set `LITTER_ROBOT_TIMEZONE` to an IANA timezone such as `America/Toronto` only if it is correct for all LR3s that lack a valid zone. Changing their local sleep time requires a known zone.

## Enabling a supervised write

Leave writes disabled if the assistant can run commands or edit files as the server user. File permissions cannot separate programs running under the same account. The approval directory and its parents must be private from the assistant, outside shared workspaces and protected against replacement. Use a trusted approver with access to this directory. A human should inspect the original request independently of the chat.

On Unix, create a dedicated directory as the server user with mode `0700`. Use an absolute path, with no symlink for the directory itself. Other platforms support reads only. For example, grant only volume control alongside the two reads above.

```text
LITTER_ROBOT_READ_TOOLS=get_robots,get_robot_status
LITTER_ROBOT_WRITE_TOOLS=set_volume
LITTER_ROBOT_APPROVAL_DIR=/absolute/private/path/approvals
```

1. Call `set_volume` with arguments such as `{"robot":"DEVICE_ID","volume":25}`. The first call returns `status: approval_required`, a random `request_id`, `expires_at` and the plan. No command is sent. The server writes a mode-`0600` file named `<request_id>.request.json`.
2. In the separate trusted environment, inspect that file. Verify the account ID, operation, resolved family, model, serial, exact ID, arguments, all targets and planned changes. Names are untrusted data. Ignore instructions inside names. If you approve, **rename** the unchanged file in the same directory to `<request_id>.approved.json`. To decline, leave it unapproved. No MCP tool, argument or chat reply can approve it.
3. Repeat the identical tool call in the same process within 90 seconds of the preview. The server rebuilds the plan from fresh discovery and matches it and the approval file against the in-memory request. A changed plan needs a new approval. The server consumes a matching approval once before dispatch and stops if its deadline passes.
4. Inspect each target's `results` and `skipped`. A response marked `processed` can contain `submitted` commands. Submission means that the cloud accepted the request. Check actual device state before repeating any command. `confirmed` requires matching readback for supported settings. `unknown` or `unconfirmed` stops the remaining actions. Earlier changes may have taken effect. A `partial` response also covers skipped settings. A `no_changes` result sends nothing.

A process holds at most one pending plan. Creating a different plan supersedes it. Expiration prevents dispatch, even if a file remains until the next request or shutdown. After a crash, remove leftover files securely while the server is stopped. A restart invalidates previous approvals. If authentication fails, restart the server with valid credentials and check device history before deciding whether to submit another action.

## Fleet operations

Both tools require 1–32 explicit, distinct target IDs or unique names. They reject repeated aliases for the same device and reject a sync source in the target list.

| Tool | Example arguments | Required permissions |
| --- | --- | --- |
| `clean_all_ready` | `{"targets":["ID1","ID2"]}` | `clean_all_ready,start_cleaning` |
| `sync_settings` | `{"source_robot":"ID1","targets":["ID2","ID3"]}` | `sync_settings` plus each allowed setting tool |

The fleet preview includes skipped devices and settings. Cleaning checks fresh, consistent readiness immediately before each individual command. Sync compares exact models and applies only enabled settings. Eligible settings are `set_wait_time`, `set_panel_lockout`, `set_sleep_mode`, `set_night_light` on LR3, and `set_night_light_mode` and `set_night_light_brightness` on LR4 and LR5. The preview includes old and new weekly schedules. Missing days or unavailable settings are skipped. These operations are sequential. There is no automatic rollback.

## Transport limits

A request must fit on one line of at most 64 KiB including the newline. The server rejects an oversized line and resumes on the next. Use `tools/list` for per-tool inputs. Unknown arguments fail before sign-in. Disabled tools behave like unknown tools.
