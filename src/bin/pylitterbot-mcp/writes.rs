//! Prepare a concrete plan from this discovery, then require independent consent.
//! Fleet commands use the same subordinate permissions and checks as single writes.
use std::{collections::HashSet, time::Instant};

use litterbot::{Account, Error, Family, Robot, Session};
use serde_json::{Value, json};

use crate::{
    catalog::{TOOLS, Tool},
    policy::{Decision, Policy},
    tools::{Outcome, message, pet_id, resolve, validate},
};

fn identity(r: &Robot) -> Value {
    json!({"family":r.family,"model":r.model(),"name":r.name(),"id":r.id(),"serial":r.serial(),"timezone":r.timezone()})
}

fn target(account: &Account, name: &Value) -> Result<usize, String> {
    let index = resolve(account, name.as_str().ok_or("Missing robot selector.")?)?;
    let r = &account.robots[index];
    if r.id().is_empty()
        || r.serial().is_empty()
        || account.robots.iter().enumerate().any(|(i, other)| {
            i != index
                && (r.serial() == other.serial()
                    || (r.family == other.family && r.id() == other.id()))
        })
    {
        return Err("Missing or ambiguous stable device identity.".into());
    }
    Ok(index)
}

fn ready(r: &Robot, op: &str, args: &Value) -> Result<(), String> {
    validate(r, op, args)?;
    if op != "reassign_pet_visit" && !r.is_online() {
        return Err("Device is offline.".into());
    }
    if op == "start_cleaning"
        && let Some(reason) = r.cleaning_blocker()
    {
        return Err(reason.into());
    }
    if op == "set_camera_audio" && !r.has_camera() {
        return Err("Missing camera identifier.".into());
    }
    if op == "set_sleep_mode"
        && r.family == Family::LitterRobot3
        && args["enabled"] == true
        && r.timezone()
            .and_then(|t| t.parse::<chrono_tz::Tz>().ok())
            .is_none()
    {
        return Err("LR3 local scheduling requires a known timezone.".into());
    }
    if op == "give_snack" {
        let state = r.status();
        if !r.is_on()
            || state["motor_jammed"] != false
            || state["chute_full"] != false
            || state["food_level"].as_u64().is_none_or(|v| v == 0)
        {
            return Err("Feeder power, food or dispenser readiness unconfirmed.".into());
        }
    }
    Ok(())
}

struct Change {
    operation: &'static str,
    args: Value,
    before: Value,
    after: Value,
}

struct Target {
    index: usize,
    changes: Vec<Change>,
    skipped: Vec<Value>,
}

impl Target {
    fn preview(&self, r: &Robot) -> Value {
        let changes: Vec<_> = self
            .changes
            .iter()
            .map(|c| {
                json!({
                    "operation":c.operation,"from":c.before,"to":c.after
                })
            })
            .collect();
        json!({"target":identity(r),"changes":changes,"skipped":self.skipped})
    }
}

// Midnight can be represented as 0 or 1440. Keep the original distinction in
// the approval and preview, so schedule comparison reflects what will be sent.
fn settings_snapshot(r: &Robot) -> Value {
    let mut state = r.status();
    if let Some(days) = state["sleep_schedule"].as_array_mut() {
        for day in days {
            let Some(name) = day["day"].as_str() else {
                continue;
            };
            let Some(i) = [
                "Sunday",
                "Monday",
                "Tuesday",
                "Wednesday",
                "Thursday",
                "Friday",
                "Saturday",
            ]
            .iter()
            .position(|d| d.eq_ignore_ascii_case(name)) else {
                continue;
            };
            let wake = match r.family {
                Family::LitterRobot4 => r.data["weekdaySleepModeEnabled"]
                    .as_object()
                    .and_then(|days| days.iter().find(|(d, _)| d.eq_ignore_ascii_case(name)))
                    .map(|(_, d)| &d["wakeTime"]),
                Family::LitterRobot5 => r.data["sleepSchedules"]
                    .as_array()
                    .and_then(|days| days.iter().find(|d| d["dayOfWeek"] == i as u64))
                    .map(|d| &d["wakeTime"]),
                _ => None,
            };
            if wake.is_some_and(|minutes| minutes == 1440 || minutes == "1440") {
                day["wake_time"] = json!("24:00:00");
            }
        }
    }
    state
}

fn sync_plan(source: &Robot, target: &Robot, plan: &mut Target, policy: &Policy) {
    if source.family != target.family
        || source.model() != target.model()
        || source.model() == "Unknown"
        || !target.is_online()
        || !source.is_online()
    {
        plan.skipped
            .push(json!({"reason":"Different model, unknown model or offline device."}));
        return;
    }
    let current = settings_snapshot(target);
    let desired = settings_snapshot(source);
    let mut settings = vec![
        ("set_wait_time", "clean_cycle_wait_time_minutes", "minutes"),
        ("set_panel_lockout", "panel_lock_enabled", "enabled"),
        ("set_sleep_mode", "sleep_schedule", "schedule"),
    ];
    if source.family == Family::LitterRobot3 {
        settings.push(("set_night_light", "night_light_mode_enabled", "enabled"));
    } else {
        settings.push(("set_night_light_mode", "night_light_mode", "mode"));
        settings.push((
            "set_night_light_brightness",
            "night_light_brightness",
            "brightness",
        ));
    }
    for (op, field, key) in settings {
        let before = &current[field];
        let after = &desired[field];
        let skipped = |reason: &str| json!({"operation":op,"reason":reason});
        if !policy.enables(op) {
            plan.skipped.push(skipped("Not enabled by host policy."));
            continue;
        }
        if before.is_null() || after.is_null() {
            plan.skipped.push(skipped("Setting unavailable."));
            continue;
        }
        let args = if op == "set_sleep_mode" {
            if [source, target].iter().any(|r| {
                r.sleep_schedule().is_none_or(|s| s.days.len() != 7)
                    || (r.family == Family::LitterRobot3
                        && r.timezone()
                            .and_then(|s| s.parse::<chrono_tz::Tz>().ok())
                            .is_none())
            }) {
                plan.skipped
                    .push(skipped("Incomplete weekly schedule or unknown timezone."));
                continue;
            }
            json!({})
        } else {
            let inputs = json!({"robot":target.id(),(key):after});
            let spec = TOOLS
                .iter()
                .find(|t| t.name == op)
                .expect("known sync setting");
            let Ok(args) = spec.arguments(Some(&inputs)) else {
                plan.skipped.push(skipped("Unsupported setting value."));
                continue;
            };
            if validate(target, op, &args).is_err() {
                plan.skipped.push(skipped("Unsupported setting value."));
                continue;
            }
            args
        };
        if before == after {
            continue;
        }
        plan.changes.push(Change {
            operation: op,
            args,
            before: before.clone(),
            after: after.clone(),
        });
    }
}

fn build_targets(
    account: &Account,
    tool: &Tool,
    args: &Value,
    policy: &Policy,
) -> Result<(Option<Robot>, Vec<Target>), String> {
    if tool.read_only() || !policy.allows(tool) || !account.discovery_errors.is_empty() {
        return Err("Write disabled or discovery incomplete.".into());
    }
    let op = tool.name;
    let source = if op == "sync_settings" {
        let r = &account.robots[target(account, &args["source_robot"])?];
        if r.family == Family::FeederRobot || !r.is_online() {
            return Err("Select an online litter box as source.".into());
        }
        Some(r.clone())
    } else {
        None
    };
    let names = if matches!(op, "clean_all_ready" | "sync_settings") {
        args["targets"]
            .as_array()
            .filter(|list| !list.is_empty())
            .ok_or("Missing targets.")?
            .as_slice()
    } else {
        std::slice::from_ref(&args["robot"])
    };
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for name in names {
        let index = target(account, name)?;
        let r = &account.robots[index];
        if !seen.insert(index) || source.as_ref().is_some_and(|s| s.serial() == r.serial()) {
            return Err("Duplicate target or source included in targets.".into());
        }
        let mut plan = Target {
            index,
            changes: Vec::new(),
            skipped: Vec::new(),
        };
        if let Some(src) = &source {
            sync_plan(src, r, &mut plan, policy);
        } else if op == "clean_all_ready" {
            if let Err(reason) = ready(r, "start_cleaning", &json!({})) {
                plan.skipped.push(json!({"reason":reason}));
            } else {
                plan.changes.push(Change {
                    operation: "start_cleaning",
                    args: json!({}),
                    before: json!("ready"),
                    after: json!("request cleaning"),
                });
            }
        } else {
            ready(r, op, args)?;
            let mut params = args.clone();
            params
                .as_object_mut()
                .ok_or("Missing arguments.")?
                .remove("robot");
            let before = match op {
                "set_camera_audio" => json!({"camera_id":r.data["cameraMetadata"]["deviceId"]}),
                "set_privacy_mode" => r.status()["privacy_mode"].clone(),
                "set_sleep_mode" => settings_snapshot(r)["sleep_schedule"].clone(),
                "reassign_pet_visit" => {
                    for key in ["from_pet", "to_pet"] {
                        params[format!("{key}_id")] =
                            json!(pet_id(account, args[key].as_str().ok_or("Missing pet.")?)?);
                    }
                    if params["from_pet_id"] == params["to_pet_id"] {
                        return Err("Choose two distinct pets.".into());
                    }
                    Value::Null
                }
                _ => Value::Null,
            };
            plan.changes.push(Change {
                operation: op,
                before,
                after: params.clone(),
                args: params,
            });
        }
        targets.push(plan)
    }
    Ok((source, targets))
}

fn privacy_confirmed(mode: &Value, enabled: bool) -> bool {
    matches!(
        (mode.as_str(), enabled),
        (Some("Normal"), false) | (Some("Privacy"), true)
    )
}

async fn apply(
    r: &mut Robot,
    s: &Session,
    change: &Change,
    source: Option<&Robot>,
) -> litterbot::Result<Value> {
    let op = change.operation;
    let result = if op == "set_sleep_mode"
        && let Some(src) = source
    {
        json!(r.copy_sleep_schedule(s, src).await?)
    } else {
        r.execute(s, op, &change.args).await?
    };
    if result == false {
        return Ok(
            json!({"status":"unconfirmed","reason":"Request did not return a positive acknowledgement."}),
        );
    }
    match op {
        "set_camera_audio" | "set_sleep_mode" if result == true => {
            Ok(json!({"status":"confirmed"}))
        }
        "set_privacy_mode" => {
            // Discard any pre-write reading. A missing or unfamiliar response is unknown.
            if let Some(state) = r.data["state"].as_object_mut() {
                state.remove("privacyMode");
            }
            r.refresh(s).await?;
            let mode = r.status()["privacy_mode"].clone();
            let matched = privacy_confirmed(&mode, change.args["enabled"] == true);
            Ok(json!({"status":if matched{"confirmed"}else{"unconfirmed"},"reported_mode":mode}))
        }
        _ => Ok(json!({"status":"submitted","confirmed":false})),
    }
}

pub async fn request(
    account: &mut Account,
    tool: &Tool,
    args: Value,
    policy: &mut Policy,
) -> Outcome {
    let (source, targets) = build_targets(account, tool, &args, policy)?;
    let preview: Vec<_> = targets
        .iter()
        .map(|t| t.preview(&account.robots[t.index]))
        .collect();
    if targets.iter().all(|t| t.changes.is_empty()) {
        return Ok(json!({"status":"no_changes","targets":preview}));
    }
    let account_id = account.user_id().map_err(|e| message(&e))?;
    if account_id.trim().is_empty() {
        return Err("Missing account ID.".into());
    }
    let plan = json!({"account_id":account_id,"tool":tool.name,"arguments":args,
        "source":source.as_ref().map(identity),"targets":preview});
    let deadline = match policy.decide(plan)? {
        Decision::Preview(mut v) => {
            if let Some(plan) = v["plan"].as_object_mut() {
                plan.remove("account_id");
            }
            return Ok(v);
        }
        Decision::Approved(deadline) => deadline,
    };

    dispatch(account, source.as_ref(), targets, deadline, apply).await
}

async fn dispatch(
    account: &mut Account,
    source: Option<&Robot>,
    targets: Vec<Target>,
    deadline: Instant,
    mut send: impl AsyncFnMut(&mut Robot, &Session, &Change, Option<&Robot>) -> litterbot::Result<Value>,
) -> Outcome {
    let mut outcomes = Vec::new();
    let mut partial = false;
    let mut abort = false;
    for t in targets {
        let r = &mut account.robots[t.index];
        let mut results = Vec::new();
        for change in t.changes {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut outcome = if abort || left.is_zero() {
                json!({"status":"skipped","reason":"Approval expired or a prior outcome was uncertain."})
            } else {
                match tokio::time::timeout(left, send(r, &account.session, &change, source)).await {
                    Ok(Ok(result)) => result,
                    Ok(Err(e)) => {
                        let mut result = json!({"status":"unknown","reason":message(&e)});
                        if matches!(e, Error::Auth(_)) {
                            result["reauthenticate"] = json!(true);
                        }
                        if change.operation == "set_camera_audio" {
                            result["reported_audio_enabled"] =
                                r.status()["camera_audio_enabled"].clone();
                        }
                        result
                    }
                    Err(_) => json!({"status":"unknown","reason":"Timed out."}),
                }
            };
            abort |= !matches!(outcome["status"].as_str(), Some("confirmed" | "submitted"));
            outcome["operation"] = json!(change.operation);
            results.push(outcome);
        }
        partial |= abort || !t.skipped.is_empty();
        outcomes.push(json!({"id":r.id(),"family":r.family,"results":results,"skipped":t.skipped}));
    }
    Ok(
        json!({"status":if partial{"partial"}else{"processed"},"targets":outcomes,
        "message":"Submitted commands are unverified. Confirm actual device state before repeating any action."}),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

    fn tool(name: &str) -> &'static Tool {
        TOOLS.iter().find(|t| t.name == name).unwrap()
    }

    fn settings_account() -> Account {
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("../../../tests/fixtures/robot_snapshots.json"))
                .unwrap();
        let source = rows.iter().find(|r| r["family"] == "LitterRobot4").unwrap()["input"].clone();
        let mut account = Account::new(Session::new(None).unwrap());
        for i in 0..4 {
            let mut data = source.clone();
            data["name"] = json!(format!("robot{i}"));
            data["serial"] = json!(format!("serial{i}"));
            data["unitId"] = json!(i);
            if i != 0 {
                data["weekdaySleepModeEnabled"]["Saturday"]["isEnabled"] = json!(true);
                data["weekdaySleepModeEnabled"]["Monday"]["wakeTime"] = json!(1440);
                data["cleanCycleWaitTime"] = json!(15);
            }
            account
                .robots
                .push(Robot::new(Family::LitterRobot4, data).unwrap());
        }
        account
    }

    #[tokio::test]
    async fn sync_uses_explicit_targets_complete_week_and_reports_partial_changes() {
        let mut a = settings_account();
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let p = Policy::testing(&dir, &["sync_settings", "set_sleep_mode"]);
        assert!(!p.allows(tool("set_wait_time")));
        let sync = tool("sync_settings");
        let plan = |v: &Value| build_targets(&a, sync, v, &p);
        assert!(plan(&json!({"source_robot":"0","targets":["1","robot1"]})).is_err());
        assert!(plan(&json!({"source_robot":"0","targets":["0"]})).is_err());
        let (source, targets) = plan(&json!({"source_robot":"0","targets":["1","2","3"]})).unwrap();
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].changes.len(), 1);
        let c = &targets[0].changes[0];
        assert_eq!(c.operation, "set_sleep_mode");
        assert_eq!(c.after[6]["is_enabled"], false);
        assert_ne!(c.before[1]["wake_time"], c.after[1]["wake_time"]);
        assert_eq!(c.before[1]["wake_time"], "24:00:00");
        assert_eq!(c.after.as_array().unwrap().len(), 7);
        let output = dispatch(
            &mut a,
            source.as_ref(),
            targets,
            Instant::now() + Duration::from_secs(10),
            async |r: &mut Robot, _: &Session, _: &Change, _: Option<&Robot>| match r.id().as_str()
            {
                "1" => Ok(json!({"status":"confirmed"})),
                "2" => Err(Error::Protocol("private upstream details".into())),
                _ => panic!("later command must be skipped"),
            },
        )
        .await
        .unwrap();
        assert_eq!(output["status"], "partial");
        for (i, state) in ["confirmed", "unknown", "skipped"].iter().enumerate() {
            assert_eq!(output["targets"][i]["results"][0]["status"], *state);
        }
        assert!(!output.to_string().contains("private upstream details"));
        a.discovery_errors
            .push((Family::LitterRobot5, Error::Protocol("unavailable".into())));
        assert!(build_targets(&a, sync, &json!({"source_robot":"0","targets":["1"]}), &p).is_err());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn individual_preflight_and_privacy_confirmation_are_conservative() {
        let mut a = settings_account();
        let r = &mut a.robots[0];
        // Fixture timestamp is stale, even though the display says Ready.
        assert!(ready(r, "start_cleaning", &json!({})).is_err());
        r.data["isOnline"] = json!(false);
        assert!(ready(r, "set_wait_time", &json!({"minutes":7})).is_err());
        assert!(!privacy_confirmed(&Value::Null, false));
        assert!(!privacy_confirmed(&json!("Unknown"), true));
        assert!(!privacy_confirmed(&json!("Normal"), true));
        assert!(privacy_confirmed(&json!("Normal"), false));
    }
}
