use litterbot::{Account, Family, Robot};
use serde_json::{Value, json};

use unicode_casefold::UnicodeCaseFold;

use crate::compound;

pub type Outcome = Result<Value, String>;

pub fn resolve(account: &Account, identifier: &str) -> Result<usize, String> {
    let name = identifier.case_fold().collect::<String>();
    account
        .robots
        .iter()
        .position(|robot| robot.id() == identifier || robot.name().case_fold().eq(name.chars()))
        .ok_or_else(|| {
            let names = account
                .robots
                .iter()
                .map(|r| {
                    if r.name().is_empty() {
                        r.id()
                    } else {
                        r.name().to_owned()
                    }
                })
                .collect::<Vec<_>>();
            format!(
                "No robot found matching '{identifier}'. Available: {}",
                names.join(", ")
            )
        })
}

fn pet_id(account: &Account, identifier: &str) -> Result<String, String> {
    let name = identifier.case_fold().collect::<String>();
    account
        .pets
        .iter()
        .find(|p| p.id() == identifier || p.name().case_fold().eq(name.chars()))
        .map(|p| p.id().to_owned())
        .ok_or_else(|| {
            let names = account
                .pets
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>()
                .join(", ");
            format!("No pet found matching '{identifier}'. Available: {names}")
        })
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
    include(&["name", "id", "model", "serial", "is_online", "power_status"]);
    if robot.family == Family::FeederRobot {
        include(&[
            "food_level",
            "meal_insert_size",
            "last_feeding",
            "gravity_mode_enabled",
            "next_feeding",
        ]);
        return result;
    }
    include(&[
        "status",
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
            "wifi_rssi",
            "is_laser_dirty",
            "is_gas_sensor_fault_detected",
            "night_light_color",
            "next_filter_replacement_date",
            "odometer_empty_cycles",
            "odometer_filter_cycles",
            "odometer_power_cycles",
        ]);
    } else {
        result["firmware"] = Value::Null;
    }
    result
}

pub async fn run(account: &mut Account, operation: &str, args: Value) -> Outcome {
    match operation {
        "get_robots" => {
            let stale = account.refresh_robots().await.is_err();
            Ok(Value::Array(
                account
                    .robots
                    .iter()
                    .map(|robot| {
                        let mut result = summary(robot);
                        result["refresh_stale"] = json!(stale);
                        result
                    })
                    .collect(),
            ))
        }
        "get_pets" => {
            account.load_pets().await.map_err(|e| e.to_string())?;
            Ok(pets(account))
        }
        "get_robot_status" | "troubleshooting_report" => {
            let idx = resolve(account, args["robot"].as_str().unwrap())?;
            let robot = &mut account.robots[idx];
            robot
                .execute(&account.session, "refresh", &json!({}))
                .await
                .map_err(|e| e.to_string())?;
            if operation == "troubleshooting_report" {
                Ok(compound::troubleshooting(robot, &account.session).await)
            } else {
                Ok(summary(robot))
            }
        }
        "sync_settings" => compound::sync(account, args["source_robot"].as_str().unwrap()).await,
        "fleet_overview"
        | "clean_all_ready"
        | "pet_usage_report"
        | "maintenance_forecast"
        | "household_digest"
        | "robot_comparison" => compound::fleet(account, operation, args).await,
        _ => robot_tool(account, operation, args).await,
    }
}

fn action_labels(operation: &str) -> Option<(&'static str, &'static str)> {
    Some(match operation {
        "start_cleaning" => ("start cleaning", "start cleaning cycle on"),
        "reset_robot" => ("reset", "reset"),
        "give_snack" => ("dispense snack", "dispense snack from"),
        "set_power_status" => ("set power status", "set power status on"),
        "toggle_hopper" => ("toggle hopper", "toggle hopper on"),
        "reset_waste_drawer" => ("reset waste drawer", "reset waste drawer on"),
        "reset_settings" => ("reset settings", "reset settings on"),
        "change_filter" => ("change filter", "reset filter counter on"),
        "update_firmware" => ("update firmware", "trigger firmware update on"),
        "set_name" => ("rename", "rename"),
        "set_night_light" => ("set night light", "set night light on"),
        "set_night_light_brightness" => (
            "set night light brightness",
            "set night light brightness on",
        ),
        "set_night_light_mode" => ("set night light mode", "set night light mode on"),
        "set_panel_lockout" => ("set panel lockout", "set panel lockout on"),
        "set_wait_time" => ("set wait time", "set wait time on"),
        "set_sleep_mode" => ("set sleep mode", "set sleep mode on"),
        "set_panel_brightness" => ("set panel brightness", "set panel brightness on"),
        "set_volume" => ("set volume", "set volume on"),
        "set_privacy_mode" => ("set privacy mode", "set privacy mode on"),
        "set_camera_audio" => ("set camera audio", "set camera audio on"),
        "set_gravity_mode" => ("set gravity mode", "set gravity mode on"),
        _ => return None,
    })
}

fn family_error(operation: &str, robot: &Robot) -> String {
    let name = robot.name();
    let model = robot.model();
    let (subject, supported) = match operation {
        "get_insight" if robot.family == Family::LitterRobot5 => {
            return format!(
                "Insight data is not available on Litter-Robot 5 ('{name}'). Use get_activity_history instead."
            );
        }
        "change_filter" => return format!("'{name}' is not a Litter-Robot 5 (it is a {model})."),
        "toggle_hopper" => return format!("'{name}' is not a Litter-Robot 4 (it is a {model})."),
        "give_snack" | "set_gravity_mode" | "get_food_dispensed" => {
            return format!("'{name}' is not a Feeder-Robot (it is a {model}).");
        }
        "reset_robot" if robot.family != Family::FeederRobot => {
            return format!(
                "'{name}' ({model}) does not support remote reset. Only Litter-Robot 4 and 5 support this feature."
            );
        }
        "get_firmware_details" => {
            return format!(
                "Firmware details are only supported on Litter-Robot 4 and 5, but '{name}' is a {model}."
            );
        }
        "reset_waste_drawer" => ("Waste drawer reset", "3 and 5"),
        "reset_settings" => ("Settings reset", "3"),
        "update_firmware" => ("Firmware update", "4"),
        "set_volume" => ("Volume", "5"),
        "set_privacy_mode" => ("Privacy mode", "5"),
        "set_camera_audio" => ("Camera audio", "5"),
        "set_panel_brightness" => ("Panel brightness", "4 and 5"),
        "set_night_light_brightness" => ("Night light brightness", "4 and 5"),
        "set_night_light_mode" => ("Night light mode", "4 and 5"),
        "reassign_pet_visit" => ("Pet visit reassignment", "5"),
        _ => return format!("'{name}' is not a Litter-Robot (it is a {model})."),
    };
    format!("{subject} is only supported on Litter-Robot {supported}, but '{name}' is a {model}.")
}

async fn robot_tool(account: &mut Account, operation: &str, mut args: Value) -> Outcome {
    let idx = resolve(account, args["robot"].as_str().unwrap())?;
    args.as_object_mut().unwrap().remove("robot");
    if operation == "reassign_pet_visit" && account.robots[idx].family == Family::LitterRobot5 {
        for key in ["from_pet", "to_pet"] {
            let id = pet_id(account, args[key].as_str().unwrap())?;
            args[format!("{key}_id")] = json!(id);
        }
    }
    let robot = &mut account.robots[idx];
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
        return Err(family_error(operation, robot));
    }
    let name = robot.name().to_owned();
    let status = robot.status();
    let is_query = operation.starts_with("get_");
    let labels = action_labels(operation);
    if let Some((action, _)) = labels
        && status["is_online"] != true
    {
        return Err(format!("'{name}' is offline; cannot {action}."));
    }
    if operation == "set_camera_audio" && status["is_pro"] != true {
        return Err(format!(
            "Camera audio is only available on Litter-Robot 5 Pro devices, but '{name}' is a {}.",
            robot.model()
        ));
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
    let failure = || {
        labels.map_or_else(
            || format!("Failed to run {operation} on '{name}'."),
            |(_, failure)| format!("Failed to {failure} '{name}'."),
        )
    };
    let value = robot
        .execute(&account.session, operation, &args)
        .await
        .map_err(|e| {
            if labels.is_some() {
                format!("{} {e}", failure())
            } else {
                e.to_string()
            }
        })?;
    if is_query {
        return Ok(if operation == "get_firmware_details" && value.is_null() {
            json!({})
        } else {
            value
        });
    }
    if value == false {
        return Err(failure());
    }
    let state = if args["enabled"] == true {
        "enabled"
    } else {
        "disabled"
    };
    let result = match operation {
        "start_cleaning" => format!("Started cleaning cycle on '{name}'."),
        "reset_robot" => format!("Reset '{name}' successfully."),
        "give_snack" => format!("Dispensed snack from '{name}'."),
        "set_power_status" => format!(
            "Turned '{name}' {}.",
            if args["enabled"] == true { "on" } else { "off" }
        ),
        "toggle_hopper" => format!(
            "Hopper {} on '{name}'.",
            if args["is_removed"] == true {
                "removed"
            } else {
                "installed"
            }
        ),
        "reset_waste_drawer" => format!("Waste drawer reset on '{name}'."),
        "reset_settings" => format!("Settings reset on '{name}'."),
        "change_filter" => format!("Filter replacement counter reset on '{name}'."),
        "update_firmware" => format!("Firmware update triggered on '{name}'."),
        "set_name" => format!("Renamed robot to '{}'.", args["name"].as_str().unwrap()),
        "set_night_light" => format!("Night light {state} on '{name}'."),
        "set_night_light_brightness" => format!(
            "Night light brightness set to {} on '{name}'.",
            args["brightness"]
        ),
        "set_night_light_mode" => format!(
            "Night light mode set to '{}' on '{name}'.",
            args["mode"].as_str().unwrap().to_ascii_lowercase()
        ),
        "set_panel_brightness" => format!(
            "Panel brightness set to {} on '{name}'.",
            args["brightness"]
        ),
        "set_panel_lockout" => format!("Panel lockout {state} on '{name}'."),
        "set_wait_time" => format!("Wait time set to {} minutes on '{name}'.", args["minutes"]),
        "set_sleep_mode" => format!("Sleep mode {state} on '{name}'."),
        "set_volume" => format!("Volume set to {} on '{name}'.", args["volume"]),
        "set_privacy_mode" => format!("Privacy mode {state} on '{name}'."),
        "set_camera_audio" => format!("Camera audio {state} on '{name}'."),
        "set_gravity_mode" => format!("Gravity mode {state} on '{name}'."),
        "reassign_pet_visit" => format!(
            "Reassigned visit '{}' on '{name}' from '{}' to '{}'.",
            args["event_id"].as_str().unwrap(),
            args["from_pet"].as_str().unwrap(),
            args["to_pet"].as_str().unwrap()
        ),
        _ => return Err(format!("Unknown robot operation '{operation}'.")),
    };
    Ok(json!(result))
}
