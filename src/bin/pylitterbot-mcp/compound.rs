use std::collections::BTreeMap;

use litterbot::{Account, Family, Robot, Session};
use serde_json::{Map, Value, json};

use crate::tools::{Outcome, message, pets, summary};

fn needs_attention(state: &Value) -> bool {
    state["is_online"] != true
        || state["is_waste_drawer_full"] == true
        || matches!(
            state["status"].as_str(),
            Some(
                "Motor Fault"
                    | "Bonnet Removed"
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

fn health(robot: &Robot) -> &'static str {
    let s = robot.status();
    if !robot.is_online()
        || !robot.is_on()
        || needs_attention(&s)
        || s["is_gas_sensor_fault_detected"] == true
        || s["is_laser_dirty"] == true
    {
        return "needs_attention";
    }
    if robot.family == Family::FeederRobot {
        if s["motor_jammed"] == true || s["chute_full"] == true || s["food_level"] == 0 {
            return "needs_attention";
        }
        if !s["food_level"].is_number() || s["motor_jammed"] != false || s["chute_full"] != false {
            return "unknown";
        }
    } else if s["status"] == "Unknown" || s["status"].is_null() {
        return "unknown";
    }
    "healthy"
}

fn assign_visits(rows: &[Value], counts: &mut BTreeMap<String, usize>) -> usize {
    let mut unassigned = 0;
    for visit in rows.iter().filter(|row| row["action"] == "PET_VISIT") {
        if let Some(count) = visit["pet_id"].as_str().and_then(|id| counts.get_mut(id)) {
            *count += 1;
        } else {
            unassigned += 1;
        }
    }
    unassigned
}

async fn usage(account: &mut Account) -> Value {
    let mut counts = account
        .pets
        .iter()
        .map(|pet| (pet.id().to_owned(), 0))
        .collect();
    let mut robots = Vec::new();
    let mut supported = 0;
    for robot in &mut account.robots {
        let mut coverage = json!({"id":robot.id(),"name":robot.name()});
        if robot.family != Family::LitterRobot5 {
            coverage["error"] = json!("Pet attribution unavailable for this model.");
        } else {
            match robot
                .execute(
                    &account.session,
                    "get_activity_history",
                    &json!({"limit":100}),
                )
                .await
            {
                Ok(Value::Array(rows)) => {
                    supported += 1;
                    let dates = rows.iter().filter_map(|row| row["timestamp"].as_str());
                    coverage["records"] = json!(rows.len());
                    coverage["first_at"] = json!(dates.clone().min());
                    coverage["last_at"] = json!(dates.max());
                    coverage["unassigned_visits"] = json!(assign_visits(&rows, &mut counts));
                }
                Ok(_) => coverage["error"] = json!("Invalid activity history."),
                Err(e) => coverage["error"] = json!(message(&e)),
            }
        }
        robots.push(coverage)
    }
    let pets = account
        .pets
        .iter()
        .map(|p| {
            json!({"id":p.id(),"name":p.name(),
        "identified_visits":(supported>0).then(||counts[p.id()])})
        })
        .collect::<Vec<_>>();
    json!({"robots":robots,"pets":pets,"scope":"Identifiable visits in at most 100 recent activity rows per LR5. See coverage and unassigned counts."})
}

pub async fn report(account: &mut Account, operation: &str, args: Value) -> Outcome {
    match operation {
        "fleet_overview" => {
            let mut fleet = json!({"healthy":[],"needs_attention":[],"unknown":[],"total_robots":account.robots.len()});
            for robot in &account.robots {
                fleet[health(robot)]
                    .as_array_mut()
                    .expect("group")
                    .push(summary(robot));
            }
            Ok(fleet)
        }
        "maintenance_forecast" => {
            let mut forecasts = Vec::new();
            for robot in account
                .robots
                .iter_mut()
                .filter(|r| r.family != Family::FeederRobot)
            {
                let state = robot.status();
                let remaining = remaining_cycles(&state);
                let insight = robot
                    .execute(&account.session, "get_insight", &json!({"days":7}))
                    .await;
                let average = insight
                    .as_ref()
                    .ok()
                    .and_then(|v| v["average_cycles"].as_f64())
                    .filter(|v| *v >= 0.);
                let days = average
                    .filter(|v| *v > 0.)
                    .map(|v| ((remaining as f64 / v) * 10.).round_ties_even() / 10.);
                let error = if average.is_none() {
                    Some(
                        insight
                            .as_ref()
                            .err()
                            .map(message)
                            .unwrap_or("Missing average."),
                    )
                } else {
                    None
                };
                forecasts.push(json!({"id":robot.id(),"name":robot.name(),"waste_drawer_level":state["waste_drawer_level"],
                    "cycles_remaining":remaining,"avg_cycles_per_day":average,"estimated_days_remaining":days,"error":error}));
            }
            let days = |r: &Value| {
                r["estimated_days_remaining"]
                    .as_f64()
                    .unwrap_or(f64::INFINITY)
            };
            forecasts.sort_by(|a, b| days(a).total_cmp(&days(b)));
            Ok(json!({"forecasts":forecasts}))
        }
        "household_digest" => {
            let mut alerts = Vec::new();
            let mut robots = Vec::new();
            let mut total = Some(0u64);
            for robot in &mut account.robots {
                let group = health(robot);
                if group != "healthy" {
                    alerts.push(json!({"id":robot.id(),"name":robot.name(),"group":group,"status":robot.status()["status"]}));
                }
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
                let cycles = insight
                    .as_ref()
                    .ok()
                    .and_then(|v| v["total_cycles"].as_u64());
                total = total.zip(cycles).and_then(|(a, b)| a.checked_add(b));
                let error = if cycles.is_none() {
                    Some(
                        insight
                            .as_ref()
                            .err()
                            .map(message)
                            .unwrap_or("Missing cycle count."),
                    )
                } else {
                    None
                };
                robots.push(json!({"id":robot.id(),"name":robot.name(),"cycles":cycles,
                    "average_per_day":insight.as_ref().ok().and_then(|v|v["average_cycles"].as_f64()),"error":error}));
            }
            Ok(
                json!({"period_days":args["days"],"total_cycles":total,"partial":total.is_none(),
                "robots":robots,"pets":pets(account),"alerts":alerts}),
            )
        }
        "pet_usage_report" => Ok(usage(account).await),
        "robot_comparison" => Ok(comparison(account)),
        _ => Err("Unknown report.".into()),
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
                    .map(|r| (r["id"].as_str().unwrap_or("").to_owned(), r[key].clone()))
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
            .unwrap_or_else(|e| json!({"error": message(&e)}));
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
            .unwrap_or_else(|e| json!({"error":message(&e)}));
    }
    report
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
    fn feeder_faults_and_missing_levels_are_not_healthy() {
        let mut r = Robot::new(
            Family::FeederRobot,
            json!({"serial":"A","id":1,"state":{"info":{"online":false}}}),
        )
        .unwrap();
        assert_eq!(health(&r), "needs_attention");
        r.data["state"]["info"] =
            json!({"online":true,"power":true,"motorJammed":false,"chuteFull":false});
        assert_eq!(health(&r), "unknown");
        r.data["state"]["info"]["level"] = json!(5);
        assert_eq!(health(&r), "healthy");
        r.data["state"]["info"]["motorJammed"] = json!(true);
        assert_eq!(health(&r), "needs_attention");
    }

    #[test]
    fn coverage_counts_known_visits_only() {
        let mut counts = BTreeMap::from([("123".into(), 0)]);
        let unassigned = assign_visits(
            &[
                json!({"action":"PET_VISIT","pet_id":"123"}),
                json!({"action":"PET_VISIT"}),
                json!({"action":"cleaning","pet_id":"123"}),
            ],
            &mut counts,
        );
        assert_eq!(unassigned, 1);
        assert_eq!(counts["123"], 1);
    }

    #[tokio::test]
    async fn unavailable_insights_are_never_reported_as_zero_usage() {
        let mut account = Account::new(Session::new(None).unwrap());
        account.robots.push(
            Robot::new(
                Family::LitterRobot5,
                json!({"serial":"fixture","type":"LR5"}),
            )
            .unwrap(),
        );
        let forecasts = report(&mut account, "maintenance_forecast", json!({}))
            .await
            .unwrap();
        assert!(forecasts["forecasts"][0]["avg_cycles_per_day"].is_null());
        assert!(forecasts["forecasts"][0]["estimated_days_remaining"].is_null());
        assert!(forecasts["forecasts"][0]["error"].is_string());
        let digest = report(&mut account, "household_digest", json!({"days":7}))
            .await
            .unwrap();
        assert_eq!(digest["partial"], true);
        assert!(digest["total_cycles"].is_null());
        assert!(digest["robots"][0]["cycles"].is_null());
    }
}
