use std::collections::BTreeMap;

use litterbot::{Account, Error, Family, Robot, Session};
use serde_json::{Map, Value, json};

use crate::tools::{Outcome, pets, resolve, summary};

fn needs_attention(state: &Value) -> bool {
    state["is_online"] != true
        || state["is_waste_drawer_full"] == true
        || matches!(
            state["status"].as_str(),
            Some(
                "Bonnet Removed"
                    | "Cat Sensor Fault"
                    | "Drawer Full"
                    | "Drawer Almost Full - 2 Cycles Left"
                    | "Drawer Almost Full - 1 Cycle Left"
                    | "Dump + Home Position Fault"
                    | "Dump Position Fault"
                    | "Home Position Fault"
                    | "Offline"
                    | "Over Torque Fault"
                    | "Pinch Detect"
                    | "Cat Sensor Fault At Startup"
                    | "Drawer Full At Startup"
                    | "Pinch Detect At Startup"
            )
        )
}

fn clean_skip(state: &Value) -> Option<&str> {
    if state["is_online"] != true {
        return Some("offline");
    }
    match state["status"].as_str().unwrap_or("unknown") {
        "Ready" => None,
        "Cat Detected" => Some("cat detected"),
        "Cat Sensor Timing" => Some("cat sensor timing"),
        "Clean Cycle In Progress" => Some("already cleaning"),
        "Clean Cycle Complete" => Some("clean cycle completing"),
        "Drawer Full" => Some("drawer full"),
        "Drawer Almost Full - 2 Cycles Left" | "Drawer Almost Full - 1 Cycle Left" => {
            Some("drawer almost full")
        }
        "Off" => Some("powered off"),
        "Offline" => Some("offline"),
        "Clean Cycle Paused" => Some("paused"),
        "Empty Cycle" => Some("empty cycle in progress"),
        status => Some(status),
    }
}

pub async fn fleet(account: &mut Account, operation: &str, args: Value) -> Outcome {
    account.refresh_robots().await.map_err(|e| e.to_string())?;
    if matches!(operation, "household_digest" | "pet_usage_report") {
        account.load_pets().await.map_err(|e| e.to_string())?;
    }
    match operation {
        "fleet_overview" => {
            let mut healthy = Vec::new();
            let mut attention = Vec::new();
            for robot in &account.robots {
                if robot.family != Family::FeederRobot && needs_attention(&robot.status()) {
                    attention.push(summary(robot));
                } else {
                    healthy.push(summary(robot));
                }
            }
            Ok(
                json!({"needs_attention":attention,"healthy":healthy,"total_robots":account.robots.len()}),
            )
        }
        "clean_all_ready" => {
            let mut cleaned = Vec::new();
            let mut skipped = Vec::new();
            for robot in &mut account.robots {
                if robot.family == Family::FeederRobot {
                    continue;
                }
                let state = robot.status();
                let reason = match clean_skip(&state) {
                    Some(reason) => reason,
                    None => match robot
                        .execute(&account.session, "start_cleaning", &json!({}))
                        .await
                    {
                        Ok(v) if v != false => {
                            cleaned.push(json!({"name":robot.name(),"status":"cleaning started"}));
                            continue;
                        }
                        Ok(_) => "start_cleaning returned false",
                        Err(_) => "failed to start cleaning",
                    },
                };
                skipped.push(json!({"name":robot.name(),"reason":reason}));
            }
            Ok(json!({"cleaned":cleaned,"skipped":skipped}))
        }
        "maintenance_forecast" => {
            let mut result = Vec::new();
            for robot in &mut account.robots {
                if robot.family == Family::FeederRobot {
                    continue;
                }
                let state = robot.status();
                let insight = robot
                    .execute(&account.session, "get_insight", &json!({"days":7}))
                    .await
                    .unwrap_or_default();
                let average = insight["average_cycles"].as_f64().unwrap_or_default();
                let remaining = remaining_cycles(&state);
                let days = (average > 0.0)
                    .then(|| ((remaining as f64 / average) * 10.0).round_ties_even() / 10.0);
                result.push(json!({"name":robot.name(),"waste_drawer_level":state["waste_drawer_level"],
                    "cycles_remaining":remaining,"avg_cycles_per_day":average,"estimated_days_remaining":days}));
            }
            let days = |r: &Value| {
                r["estimated_days_remaining"]
                    .as_f64()
                    .unwrap_or(f64::INFINITY)
            };
            result.sort_by(|a, b| days(a).total_cmp(&days(b)));
            Ok(json!(result))
        }
        "household_digest" => {
            let mut alerts = Vec::new();
            let mut robots = Vec::new();
            let mut total = 0u64;
            for robot in &mut account.robots {
                if robot.family == Family::FeederRobot {
                    continue;
                }
                let insight = robot
                    .execute(
                        &account.session,
                        "get_insight",
                        &json!({"days":args["days"]}),
                    )
                    .await;
                let result = match insight {
                    Ok(insight) => {
                        total = total
                            .saturating_add(insight["total_cycles"].as_u64().unwrap_or_default());
                        json!({"name":robot.name(),"cycles":insight["total_cycles"],"average_per_day":insight["average_cycles"]})
                    }
                    Err(e) => {
                        let error = if matches!(e, Error::Unsupported(_)) {
                            "Insight data not supported on this model"
                        } else {
                            "Could not retrieve insight data"
                        };
                        json!({"name":robot.name(),"cycles":0,"error":error})
                    }
                };
                robots.push(result);
                let state = robot.status();
                if needs_attention(&state) {
                    alerts.push(json!({"robot":robot.name(),"status":state["status"]}));
                }
            }
            Ok(
                json!({"period_days":args["days"],"total_cycles":total,"robots":robots,"pets":pets(account),"alerts":alerts}),
            )
        }
        "pet_usage_report" => {
            let mut robots = Vec::new();
            for robot in &mut account.robots {
                if robot.family == Family::FeederRobot {
                    continue;
                }
                let activities = robot
                    .execute(
                        &account.session,
                        "get_activity_history",
                        &json!({"limit":100}),
                    )
                    .await;
                robots.push(match activities {
                    Ok(Value::Array(a)) => json!({"name":robot.name(),"activity_count":a.len()}),
                    _ => json!({"name":robot.name(),"activity_count":0,"error":"Could not retrieve activity"}),
                });
            }
            Ok(json!({"robots":robots,"pets":pets(account)}))
        }
        "robot_comparison" => Ok(comparison(account)),
        _ => Err(format!("Unknown operation '{operation}'.")),
    }
}

fn remaining_cycles(state: &Value) -> i64 {
    let fraction = state["waste_drawer_level"]
        .as_f64()
        .unwrap_or_default()
        .clamp(0.0, 100.0)
        / 100.0;
    let capacity = state["cycle_capacity"].as_f64().unwrap_or_default();
    (capacity * (1.0 - fraction)).round_ties_even().max(0.0) as i64
}

fn comparison(account: &Account) -> Value {
    let mut by_model = BTreeMap::<&str, Vec<&Robot>>::new();
    for robot in &account.robots {
        by_model.entry(robot.model()).or_default().push(robot);
    }
    let mut groups = Vec::new();
    for (model, robots) in by_model {
        let per_drawer = robots.iter().all(|r| r.family == Family::LitterRobot3);
        let summaries = robots.iter().map(|r| summary(r)).collect::<Vec<_>>();
        let mut inconsistencies = Vec::new();
        let mut outliers = Vec::new();
        if summaries.len() > 1 {
            let values = |key: &str| {
                summaries
                    .iter()
                    .map(|r| (r["name"].as_str().unwrap_or("").to_owned(), r[key].clone()))
                    .collect::<Map<_, _>>()
            };
            let waits = values("clean_cycle_wait_time_minutes");
            if waits.values().all(|v| !v.is_null())
                && waits.values().any(|v| Some(v) != waits.values().next())
            {
                inconsistencies.push(json!({"setting":"wait_time","values":waits}));
            }
            if per_drawer {
                let cycles = values("cycle_count");
                let min = cycles
                    .values()
                    .filter_map(Value::as_u64)
                    .min()
                    .unwrap_or_default();
                let max = cycles
                    .values()
                    .filter_map(Value::as_u64)
                    .max()
                    .unwrap_or_default();
                if min > 0 && max > min.saturating_mul(2) {
                    outliers.push(json!({"metric":"cycle_count","values":cycles}));
                }
            }
        }
        groups.push(json!({"model":model,"robots":summaries,"inconsistencies":inconsistencies,"outliers":outliers}));
    }
    json!({"groups":groups})
}

pub async fn troubleshooting(robot: &mut Robot, session: &Session) -> Value {
    let mut report = summary(robot);
    if robot.family != Family::FeederRobot {
        report["recent_activity"] = robot
            .execute(session, "get_activity_history", &json!({"limit":50}))
            .await
            .unwrap_or_else(|_| json!([]));
    }
    if matches!(robot.family, Family::LitterRobot4 | Family::LitterRobot5) {
        let state = robot.status();
        report["status_code"] = state["status_code"].clone();
        report["globe_motor_fault"] = state["globe_motor_fault_status"].clone();
        if robot.family == Family::LitterRobot4 {
            report["usb_fault"] = state["usb_fault_status"].clone();
        }
        report["firmware_details"] = robot
            .execute(session, "get_firmware_details", &json!({}))
            .await
            .unwrap_or_default();
    }
    report
}

/// The API exposes times either as ISO datetimes or local wall-clock times.
fn sleep_time(state: &Value) -> Option<&str> {
    let time = state["sleep_mode_start_time"].as_str()?;
    let clock = time.rsplit_once('T').map_or(time, |(_, clock)| clock);
    clock
        .get(..5)
        .filter(|v| chrono::NaiveTime::parse_from_str(v, "%H:%M").is_ok())
}

pub async fn sync(account: &mut Account, source: &str) -> Outcome {
    let idx = resolve(account, source)?;
    let source_robot = &account.robots[idx];
    let family = source_robot.family;
    let source_name = source_robot.name().to_owned();
    if family == Family::FeederRobot {
        return Err(format!("'{source_name}' is not a Litter-Robot."));
    }
    let source = source_robot.status();
    let mut targets = Vec::new();
    let mut skipped = Vec::new();
    for (index, robot) in account.robots.iter_mut().enumerate() {
        if index == idx || robot.family != family {
            continue;
        }
        let target = robot.status();
        let mut changes = Vec::new();
        let settings = [
            (
                "wait_time",
                "clean_cycle_wait_time_minutes",
                "set_wait_time",
                "minutes",
            ),
            (
                "night_light",
                "night_light_mode_enabled",
                "set_night_light",
                "enabled",
            ),
            (
                "panel_lock",
                "panel_lock_enabled",
                "set_panel_lockout",
                "enabled",
            ),
            (
                "sleep_mode",
                "sleep_mode_enabled",
                "set_sleep_mode",
                "enabled",
            ),
            (
                "night_light_brightness",
                "night_light_brightness",
                "set_night_light_brightness",
                "brightness",
            ),
            (
                "night_light_mode",
                "night_light_mode",
                "set_night_light_mode",
                "mode",
            ),
        ];
        for (label, field, operation, arg) in settings {
            if matches!(label, "night_light_mode" | "night_light_brightness")
                && family != Family::LitterRobot4
            {
                continue;
            }
            let (old, new) = (&target[field], &source[field]);
            let sleep_time_changed = operation == "set_sleep_mode"
                && new == true
                && sleep_time(&source) != sleep_time(&target);
            if new.is_null() || (old == new && !sleep_time_changed) {
                continue;
            }
            let mut arguments = json!({(arg):new});
            if operation == "set_sleep_mode" && new == true {
                let Some(start) = sleep_time(&source) else {
                    skipped.push(json!({"target":robot.name(),"skipped":"sleep_mode start time unavailable"}));
                    continue;
                };
                arguments["start_time"] = json!(start);
            }
            let result = robot.execute(&account.session, operation, &arguments).await;
            match result {
                Err(Error::Unsupported(_)) if operation == "set_sleep_mode" => {
                    skipped.push(json!({"target":robot.name(),"skipped":"sleep_mode not supported on this model"}));
                }
                Ok(v) if v != false => {
                    changes.push(if operation == "set_sleep_mode" {
                        format!(
                            "{label}: {old} {:?} -> {new} {:?}",
                            sleep_time(&target),
                            sleep_time(&source)
                        )
                    } else {
                        format!("{label}: {old} -> {new}")
                    });
                }
                Ok(_) => return Err(format!("Failed to sync '{label}' on '{}'.", robot.name())),
                Err(e) => return Err(e.to_string()),
            }
        }
        targets.push(json!({"name":robot.name(),"changes":changes}));
    }
    Ok(json!({"source":source_name,"targets":targets,"skipped":skipped}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_uses_drawer_fill_instead_of_lifetime_cycles() {
        let state = json!({"cycle_capacity":30,"cycle_count":1221,"waste_drawer_level":80.0});
        assert_eq!(remaining_cycles(&state), 6);
    }

    #[test]
    fn only_online_ready_robots_are_cleaned() {
        assert_eq!(
            clean_skip(&json!({"is_online":true,"status":"Ready"})),
            None
        );
        assert_eq!(
            clean_skip(&json!({"is_online":false,"status":"Ready"})),
            Some("offline")
        );
        assert_eq!(
            clean_skip(&json!({"is_online":true,"status":"Cat Detected"})),
            Some("cat detected")
        );
    }
}
