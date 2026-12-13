use litterbot::{Account, Error, Family, Robot, Session};
use serde_json::{Value, json};
use unicode_casefold::UnicodeCaseFold;

use crate::{catalog::Tool, compound, policy::Policy, writes};

pub type Outcome = Result<Value, String>;

pub fn message(error: &Error) -> &'static str {
    match error {
        Error::Auth(_) => "Authentication expired or rejected. Reauthenticate before continuing.",
        Error::Unsupported(_) => "Unsupported by this model.",
        Error::Invalid(_) => "Invalid or unsupported request.",
        Error::Status(status) if *status == reqwest::StatusCode::UNAUTHORIZED => "Sign in again.",
        _ => "Service response unavailable or invalid.",
    }
}

fn select<'a>(
    entries: impl Iterator<Item = (String, &'a str)>,
    identifier: &str,
) -> Result<usize, String> {
    if identifier.trim().is_empty() {
        return Err("A nonempty selector is required.".into());
    }
    let folded = identifier.case_fold().collect::<String>();
    let mut ids = Vec::new();
    let mut names = Vec::new();
    for (i, (id, name)) in entries.enumerate() {
        if id == identifier {
            ids.push(i);
        }
        if name.case_fold().eq(folded.chars()) {
            names.push(i);
        }
    }
    let matches = if ids.is_empty() { names } else { ids };
    match matches.as_slice() {
        [i] => Ok(*i),
        [] => Err("No matching target. Refresh the list and check its ID.".into()),
        _ => Err("Ambiguous target. Use a unique ID.".into()),
    }
}

pub fn resolve(account: &Account, identifier: &str) -> Result<usize, String> {
    select(
        account.robots.iter().map(|r| (r.id(), r.name())),
        identifier,
    )
}

pub fn pet_id(account: &Account, identifier: &str) -> Result<String, String> {
    let idx = select(
        account.pets.iter().map(|p| (p.id().to_owned(), p.name())),
        identifier,
    )?;
    let id = account.pets[idx].id();
    if id.is_empty() || account.pets.iter().filter(|p| p.id() == id).count() != 1 {
        return Err("Pet ID missing or ambiguous.".into());
    }
    Ok(id.to_owned())
}

pub fn pets(account: &Account) -> Value {
    Value::Array(account.pets.iter().map(|p| p.summary()).collect())
}

pub fn summary(robot: &Robot) -> Value {
    let state = robot.status();
    let mut result = json!({});
    let mut include = |fields: &[&str]| {
        for &field in fields {
            result[field] = state[field].clone();
        }
    };
    include(&["name", "id", "model", "is_online", "is_on", "power_status"]);
    if robot.family == Family::FeederRobot {
        include(&[
            "food_level",
            "motor_jammed",
            "chute_full",
            "meal_insert_size",
            "last_feeding",
            "gravity_mode_enabled",
            "next_feeding",
        ]);
        return result;
    }
    include(&[
        "status",
        "is_waste_drawer_full",
        "waste_drawer_level",
        "cycle_count",
        "cycle_capacity",
        "is_sleeping",
        "clean_cycle_wait_time_minutes",
        "firmware",
        "sleep_mode_enabled",
        "sleep_schedule",
    ]);
    if matches!(robot.family, Family::LitterRobot4 | Family::LitterRobot5) {
        include(&[
            "litter_level",
            "night_light_mode",
            "pet_weight",
            "panel_brightness",
        ]);
    }
    if robot.family == Family::LitterRobot4 {
        include(&[
            "night_light_brightness",
            "globe_motor_fault_status",
            "hopper_status",
            "litter_level_state",
        ]);
    } else if robot.family == Family::LitterRobot5 {
        include(&[
            "is_pro",
            "privacy_mode",
            "sound_volume",
            "camera_audio_enabled",
            "camera_audio_verified_at",
            "camera_audio_pending",
            "wifi_rssi",
            "is_laser_dirty",
            "is_gas_sensor_fault_detected",
            "night_light_color",
            "next_filter_replacement_date",
            "odometer_empty_cycles",
            "odometer_filter_cycles",
            "odometer_power_cycles",
        ]);
        if !robot.has_camera() || result["camera_audio_verified_at"].is_null() {
            result["camera_audio_enabled"] = Value::Null;
        }
    } else {
        result["firmware"] = Value::Null;
    }
    result
}

pub fn validate(robot: &Robot, operation: &str, args: &Value) -> Result<(), String> {
    use Family::*;
    let allowed = match operation {
        "get_food_dispensed" | "give_snack" | "set_gravity_mode" => robot.family == FeederRobot,
        "change_filter" | "set_volume" | "set_privacy_mode" | "set_camera_audio"
        | "reassign_pet_visit" => robot.family == LitterRobot5,
        "toggle_hopper" | "update_firmware" => robot.family == LitterRobot4,
        "reset_settings" => robot.family == LitterRobot3,
        "reset_waste_drawer" => matches!(robot.family, LitterRobot3 | LitterRobot5),
        "reset_robot"
        | "get_firmware_details"
        | "set_night_light_brightness"
        | "set_panel_brightness"
        | "set_night_light_mode" => matches!(robot.family, LitterRobot4 | LitterRobot5),
        "start_cleaning"
        | "set_sleep_mode"
        | "set_wait_time"
        | "set_power_status"
        | "get_activity_history" => robot.family != FeederRobot,
        "get_insight" => matches!(robot.family, LitterRobot3 | LitterRobot4),
        "set_name" | "set_panel_lockout" | "set_night_light" => true,
        _ => return Err(format!("Unknown robot operation '{operation}'.")),
    };
    if !allowed {
        return Err("Operation unsupported by this device.".into());
    }

    let status = robot.status();
    if operation == "set_camera_audio" && status["is_pro"] != true {
        return Err("Camera audio is only available on LR5 Pro.".into());
    }
    if operation == "set_sleep_mode"
        && args.get("wake_time").is_some()
        && robot.family == LitterRobot3
    {
        return Err("wake_time is only supported on Litter-Robot 4 and 5.".into());
    }
    if operation == "set_night_light_brightness"
        && robot.family == LitterRobot4
        && !matches!(args["brightness"].as_i64(), Some(25 | 50 | 100))
    {
        return Err(format!(
            "Invalid brightness {}. Must be one of: [25, 50, 100]",
            args["brightness"]
        ));
    }
    if operation == "set_wait_time"
        && robot.family == LitterRobot3
        && !matches!(args["minutes"].as_i64(), Some(3 | 7 | 15))
    {
        return Err(format!(
            "Invalid wait time {} for Litter-Robot 3. Must be one of: [3, 7, 15]",
            args["minutes"]
        ));
    }

    Ok(())
}

async fn audio(robot: &mut Robot, session: &Session) {
    if robot.has_camera() {
        // Never substitute a requested or historical value for reported settings.
        let _ = robot.refresh_camera_audio_enabled(session).await;
    }
}

fn discovery_errors(account: &Account) -> Vec<Value> {
    account
        .discovery_errors
        .iter()
        .map(|(family, e)| json!({"family":family,"error":message(e)}))
        .collect()
}

pub async fn run(
    account: &mut Account,
    tool: &Tool,
    args: Value,
    policy: &mut Policy,
    timezone: Option<chrono_tz::Tz>,
) -> Outcome {
    if !policy.allows(tool) {
        return Err("Tool disabled.".into());
    }
    let op = tool.name;
    if matches!(
        op,
        "get_pets" | "pet_usage_report" | "household_digest" | "reassign_pet_visit"
    ) {
        account
            .load_pet_summaries()
            .await
            .map_err(|e| message(&e))?;
        if op == "get_pets" {
            return Ok(pets(account));
        }
    }
    // A list call also retries failed families and discovers changes to household membership.
    let discovery = account.load_robots().await;
    if let Some(tz) = timezone {
        for r in &mut account.robots {
            if r.family == Family::LitterRobot3
                && r.timezone()
                    .and_then(|name| name.parse::<chrono_tz::Tz>().ok())
                    .is_none()
            {
                r.set_lr3_timezone(tz);
            }
        }
    }
    if op == "get_robots" {
        let errors = discovery_errors(account);
        if discovery.is_err() && errors.is_empty() {
            return Err("Discovery unavailable.".into());
        }
        let mut rows = Vec::new();
        for robot in &mut account.robots {
            let stale = account
                .discovery_errors
                .iter()
                .any(|(f, _)| *f == robot.family);
            if !stale {
                audio(robot, &account.session).await;
            }
            let mut row = summary(robot);
            row["family"] = json!(robot.family);
            row["refresh_stale"] = json!(stale);
            if stale && robot.has_camera() {
                row["camera_audio_enabled"] = Value::Null;
            }
            rows.push(row);
        }
        return Ok(json!({"robots":rows,"partial":!errors.is_empty(),"discovery_errors":errors}));
    }
    if account
        .discovery_errors
        .iter()
        .any(|(_, e)| matches!(e, Error::Auth(_)))
    {
        return Err("Sign in again. Account discovery was rejected.".into());
    }
    discovery.map_err(|e| message(&e))?;
    if !account.discovery_errors.is_empty() {
        return Err(
            "Incomplete discovery. Check get_robots for missing families and retry when available."
                .into(),
        );
    }
    if !tool.read_only() {
        return writes::request(account, tool, args, policy).await;
    }
    match op {
        "fleet_overview"
        | "pet_usage_report"
        | "maintenance_forecast"
        | "household_digest"
        | "robot_comparison" => {
            if matches!(op, "fleet_overview" | "robot_comparison") {
                for robot in &mut account.robots {
                    audio(robot, &account.session).await;
                }
            }
            compound::report(account, op, args).await
        }
        "get_robot_status"
        | "troubleshooting_report"
        | "get_activity_history"
        | "get_insight"
        | "get_food_dispensed"
        | "get_firmware_details" => {
            let idx = resolve(account, args["robot"].as_str().ok_or("Missing robot.")?)?;
            let robot = &mut account.robots[idx];
            if matches!(op, "get_robot_status" | "troubleshooting_report") {
                audio(robot, &account.session).await;
                if op == "troubleshooting_report" {
                    return Ok(compound::troubleshooting(robot, &account.session).await);
                }
                return Ok(summary(robot));
            }
            validate(robot, op, &args)?;
            robot
                .execute(&account.session, op, &args)
                .await
                .map_err(|e| message(&e).to_owned())
        }
        _ => Err("Unknown read operation.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_ids_take_precedence_and_duplicate_matches_fail_closed() {
        let mut entries = [
            ("1".to_owned(), "2"),
            ("2".to_owned(), "Straße"),
            ("3".to_owned(), "STRASSE"),
        ];
        for _ in 0..2 {
            let idx = select(entries.iter().cloned(), "2").unwrap();
            assert_eq!(entries[idx].0, "2");
            assert!(select(entries.iter().cloned(), "strasse").is_err());
            assert!(select(entries.iter().cloned(), " ").is_err());
            entries.reverse();
        }
        assert!(
            select(
                [("1".to_owned(), "A"), ("1".to_owned(), "B")].into_iter(),
                "1"
            )
            .is_err()
        );
    }

    #[test]
    fn audio_reports_require_dedicated_readback() {
        let mut robot = Robot::new(
            Family::LitterRobot5,
            json!({
                "serial":"A","type":"LR5_PRO","cameraMetadata":{"deviceId":"C"},
                "soundSettings":{"cameraAudioEnabled":false}
            }),
        )
        .unwrap();
        assert!(summary(&robot)["camera_audio_enabled"].is_null());
        robot.data["cameraAudioEnabled"] = json!(true);
        robot.data["cameraAudioVerifiedAt"] = json!("2026-12-12T10:00:00Z");
        assert_eq!(summary(&robot)["camera_audio_enabled"], true);
        robot.data["cameraAudioEnabled"] = Value::Null;
        assert!(summary(&robot)["camera_audio_enabled"].is_null());
    }

    #[test]
    fn enforces_family_and_setting_limits() {
        let robot = Robot::new(
            Family::LitterRobot3,
            json!({"litterRobotSerial":"A","litterRobotId":3}),
        )
        .unwrap();
        assert!(validate(&robot, "reset_robot", &json!({})).is_err());
        assert!(validate(&robot, "set_wait_time", &json!({"minutes":25})).is_err());
        assert!(validate(&robot, "set_wait_time", &json!({"minutes":7})).is_ok());
    }
}
