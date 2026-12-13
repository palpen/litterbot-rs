use serde_json::{Map, Value, json};

pub struct Tool {
    pub name: &'static str,
    description: &'static str,
    arguments: &'static [&'static str],
}

pub static TOOLS: &[Tool] = &[
    Tool {
        name: "get_robots",
        description: "Rediscover robots and return summaries, per-device freshness and any unavailable families.",
        arguments: &[],
    },
    Tool {
        name: "get_robot_status",
        description: "Get detailed status for one robot.",
        arguments: &["robot"],
    },
    Tool {
        name: "get_activity_history",
        description: "Get the activity log, including available event and pet IDs for LR5 visits.",
        arguments: &["robot", "limit"],
    },
    Tool {
        name: "get_insight",
        description: "Get usage analytics for a Litter-Robot over a time period.",
        arguments: &["robot", "days"],
    },
    Tool {
        name: "get_food_dispensed",
        description: "Get the amount of food dispensed by a Feeder-Robot over a time period.",
        arguments: &["robot", "hours"],
    },
    Tool {
        name: "get_pets",
        description: "List all pets linked to the account.",
        arguments: &[],
    },
    Tool {
        name: "reassign_pet_visit",
        description: "Reassign a detected pet visit to a different pet (Litter-Robot 5 only).",
        arguments: &["robot", "event_id", "from_pet", "to_pet"],
    },
    Tool {
        name: "start_cleaning",
        description: "Start a clean cycle on a Litter-Robot.",
        arguments: &["robot"],
    },
    Tool {
        name: "reset_robot",
        description: "Remote reset a Litter-Robot (LR4/LR5 only, clears errors).",
        arguments: &["robot"],
    },
    Tool {
        name: "give_snack",
        description: "Dispense food from a Feeder-Robot.",
        arguments: &["robot"],
    },
    Tool {
        name: "set_power_status",
        description: "Turn a Litter-Robot on or off.",
        arguments: &["robot", "enabled"],
    },
    Tool {
        name: "toggle_hopper",
        description: "Enable or disable the litter hopper on a Litter-Robot 4.",
        arguments: &["robot", "is_removed"],
    },
    Tool {
        name: "reset_waste_drawer",
        description: "Reset the waste drawer level indicator on a Litter-Robot 3 or 5.",
        arguments: &["robot"],
    },
    Tool {
        name: "reset_settings",
        description: "Reset a Litter-Robot 3 to default settings.",
        arguments: &["robot"],
    },
    Tool {
        name: "change_filter",
        description: "Reset the filter replacement counter on a Litter-Robot 5.",
        arguments: &["robot"],
    },
    Tool {
        name: "update_firmware",
        description: "Trigger a firmware update on a Litter-Robot 4.",
        arguments: &["robot"],
    },
    Tool {
        name: "get_firmware_details",
        description: "Get firmware version details for a Litter-Robot 4 or 5.",
        arguments: &["robot"],
    },
    Tool {
        name: "set_name",
        description: "Rename a robot.",
        arguments: &["robot", "name"],
    },
    Tool {
        name: "set_night_light",
        description: "Enable or disable the night light on a robot.",
        arguments: &["robot", "enabled"],
    },
    Tool {
        name: "set_night_light_brightness",
        description: "Set the night light brightness on a Litter-Robot 4 or 5.",
        arguments: &["robot", "brightness"],
    },
    Tool {
        name: "set_night_light_mode",
        description: "Set the night light mode on a Litter-Robot 4 or 5.",
        arguments: &["robot", "mode"],
    },
    Tool {
        name: "set_panel_lockout",
        description: "Enable or disable the button lock on a robot.",
        arguments: &["robot", "enabled"],
    },
    Tool {
        name: "set_wait_time",
        description: "Set the clean cycle delay on a Litter-Robot.",
        arguments: &["robot", "minutes"],
    },
    Tool {
        name: "set_sleep_mode",
        description: "Configure sleep mode on a Litter-Robot.",
        arguments: &["robot", "enabled", "start_time", "wake_time"],
    },
    Tool {
        name: "set_panel_brightness",
        description: "Set the panel display brightness on a Litter-Robot 4 or 5.",
        arguments: &["robot", "brightness"],
    },
    Tool {
        name: "set_volume",
        description: "Set the sound volume on a Litter-Robot 5.",
        arguments: &["robot", "volume"],
    },
    Tool {
        name: "set_privacy_mode",
        description: "Enable or disable privacy mode on a Litter-Robot 5.",
        arguments: &["robot", "enabled"],
    },
    Tool {
        name: "set_camera_audio",
        description: "Enable or disable camera audio on a Litter-Robot 5 (Pro only).",
        arguments: &["robot", "enabled"],
    },
    Tool {
        name: "set_gravity_mode",
        description: "Enable or disable gravity mode on a Feeder-Robot.",
        arguments: &["robot", "enabled"],
    },
    Tool {
        name: "fleet_overview",
        description: "Get a prioritized overview of all robots.",
        arguments: &[],
    },
    Tool {
        name: "clean_all_ready",
        description: "Preview and request cleaning on selected ready robots. Requires independent approval.",
        arguments: &["targets"],
    },
    Tool {
        name: "sync_settings",
        description: "Preview and copy compatible settings to selected robots of the same model. Requires independent approval.",
        arguments: &["source_robot", "targets"],
    },
    Tool {
        name: "pet_usage_report",
        description: "Count identifiable LR5 pet visits in up to 100 recent activities per robot. Includes coverage and gaps.",
        arguments: &[],
    },
    Tool {
        name: "maintenance_forecast",
        description: "Estimate when each Litter-Robot's waste drawer will be full.",
        arguments: &[],
    },
    Tool {
        name: "household_digest",
        description: "Generate a time-bounded household activity digest.",
        arguments: &["days"],
    },
    Tool {
        name: "troubleshooting_report",
        description: "Generate a diagnostic report for a robot.",
        arguments: &["robot"],
    },
    Tool {
        name: "robot_comparison",
        description: "Compare settings and performance across all robots.",
        arguments: &[],
    },
];

fn valid_text(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 256 && !s.chars().any(char::is_control)
}

fn field(tool: &str, key: &str) -> Value {
    match key {
        "targets" => json!({"type":"array","minItems":1,"maxItems":32,"uniqueItems":true,
            "items":{"type":"string","minLength":1,"maxLength":256},
            "description":"Explicit target IDs or unique robot names. No wildcard."}),
        "robot" | "source_robot" => {
            json!({"type":"string","minLength":1,"maxLength":256,"description":"Exact robot ID (preferred) or unique case-insensitive name."})
        }
        "from_pet" | "to_pet" => {
            json!({"type":"string","minLength":1,"maxLength":256,"description":"Exact pet ID (preferred) or unique case-insensitive name."})
        }
        "enabled" => json!({"type":"boolean","description":"Enable or disable the setting."}),
        "is_removed" => {
            json!({"type":"boolean","description":"True removes the hopper. False installs it."})
        }
        "minutes" => {
            json!({"type":"integer","enum":[3,7,15,25,30],"description":"The LR3 accepts 3, 7 or 15 minutes."})
        }
        "volume" => json!({"type":"integer","minimum":0,"maximum":100}),
        "brightness" if tool == "set_panel_brightness" => {
            json!({"type":"integer","enum":[25,50,100]})
        }
        "brightness" => {
            json!({"type":"integer","minimum":0,"maximum":100,"description":"The LR4 accepts 25, 50 or 100."})
        }
        "mode" => json!({"type":"string","description":"off, on or auto (case-insensitive)."}),
        "start_time" | "wake_time" => {
            json!({"type":["string","null"],"default":null,"description":"24-hour local time in HH:MM format. Enabling sleep requires start_time. LR4 and LR5 support wake_time."})
        }
        "limit" => json!({"type":"integer","minimum":1,"maximum":500,"default":100}),
        "hours" => json!({"type":"integer","minimum":1,"maximum":168,"default":24}),
        "days" => {
            json!({"type":"integer","minimum":1,"maximum":365,"default":if tool == "household_digest" {7} else {30}})
        }
        "name" => json!({"type":"string","description":"New robot name."}),
        "event_id" => json!({"type":"string","description":"ID of the visit to reassign."}),
        _ => unreachable!("unknown catalog field"),
    }
}

impl Tool {
    // New tools fail closed until classified and implemented.
    pub fn read_only(&self) -> bool {
        matches!(
            self.name,
            "get_robots"
                | "get_robot_status"
                | "get_activity_history"
                | "get_insight"
                | "get_food_dispensed"
                | "get_pets"
                | "get_firmware_details"
                | "fleet_overview"
                | "pet_usage_report"
                | "maintenance_forecast"
                | "household_digest"
                | "troubleshooting_report"
                | "robot_comparison"
        )
    }

    pub fn descriptor(&self, structured: bool) -> Value {
        let properties: Map<_, _> = self
            .arguments
            .iter()
            .map(|k| (k.to_string(), field(self.name, k)))
            .collect();
        let required: Vec<_> = self
            .arguments
            .iter()
            .filter(|k| properties[**k].get("default").is_none())
            .collect();
        let mut tool = json!({"name":self.name,"description":self.description,
            "annotations":{"readOnlyHint":self.read_only(),"destructiveHint":!self.read_only(),"openWorldHint":true},
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}});
        if structured {
            tool["outputSchema"] = match self.name {
                "get_pets" | "get_activity_history" => json!({"type":"object","properties":
                    {"result":{"type":"array","items":{"type":"object"}}},"required":["result"]}),
                _ => json!({"type":"object"}),
            };
        }
        tool
    }

    /// Validate the same schema we advertise and apply its defaults before login or dispatch.
    pub fn arguments(&self, input: Option<&Value>) -> Result<Value, String> {
        let mut args = match input {
            None => Map::new(),
            Some(Value::Object(fields)) => fields.clone(),
            _ => return Err("Tool arguments must be an object.".into()),
        };
        for key in args.keys() {
            if !self.arguments.contains(&key.as_str()) {
                return Err("Unknown argument.".into());
            }
        }
        for &key in self.arguments {
            let spec = field(self.name, key);
            let Some(value) = args.get(key) else {
                if let Some(default) = spec.get("default") {
                    if !default.is_null() {
                        args.insert(key.into(), default.clone());
                    }
                    continue;
                }
                return Err(format!("Missing required argument '{key}'."));
            };
            if spec["type"].is_array() && value.is_null() {
                args.remove(key);
                continue;
            }
            let valid = match spec["type"].as_str() {
                Some("integer") => {
                    value.is_i64() || value.as_u64().is_some_and(|n| i64::try_from(n).is_ok())
                }
                Some("array") => value.as_array().is_some_and(|a| {
                    let mut seen = std::collections::HashSet::new();
                    (1..=32).contains(&a.len())
                        && a.iter()
                            .all(|v| v.as_str().is_some_and(|s| valid_text(s) && seen.insert(s)))
                }),
                Some("boolean") => value.is_boolean(),
                _ => value.as_str().is_some_and(valid_text),
            };
            if !valid {
                return Err(format!("Invalid type, length or value for '{key}'."));
            }
            if let Some(n) = value.as_i64()
                && (spec["minimum"].as_i64().is_some_and(|min| n < min)
                    || spec["maximum"].as_i64().is_some_and(|max| n > max)
                    || spec["enum"]
                        .as_array()
                        .is_some_and(|values| !values.contains(value)))
            {
                let reason = match key {
                    "limit" => "limit must be between 1 and 500.".into(),
                    "hours" => "hours must be between 1 and 168.".into(),
                    "days" => "days must be between 1 and 365.".into(),
                    "minutes" => {
                        format!("Invalid wait time {n}. Must be one of: [3, 7, 15, 25, 30]")
                    }
                    "brightness" if self.name == "set_panel_brightness" => {
                        format!("Invalid brightness {n}. Must be one of: 25, 50, 100")
                    }
                    "brightness" | "volume" => {
                        format!("Invalid {key} {n}. Must be between 0 and 100.")
                    }
                    _ => format!("'{key}' is outside its allowed values."),
                };
                return Err(reason);
            }
        }
        if self.name == "set_night_light_mode" {
            let mode = args["mode"].as_str().unwrap().to_ascii_uppercase();
            if !matches!(mode.as_str(), "ON" | "OFF" | "AUTO") {
                return Err(format!(
                    "Invalid night light mode '{mode}'. Valid modes: off, on, auto"
                ));
            }
            args.insert("mode".into(), json!(mode));
        }
        for key in ["event_id", "name"] {
            if let Some(s) = args.get(key).and_then(Value::as_str) {
                if s.trim().is_empty() {
                    return Err(format!("{key} must be a non-empty string."));
                }
                args.insert(key.into(), json!(s.trim()));
            }
        }
        if self.name == "set_sleep_mode" {
            if args["enabled"] == false {
                args.remove("start_time");
                args.remove("wake_time");
            }
            if args["enabled"] == true && args.get("start_time").is_none() {
                return Err("start_time is required when enabling sleep mode.".into());
            }
            for key in ["start_time", "wake_time"] {
                if let Some(value) = args.get(key).and_then(Value::as_str) {
                    chrono::NaiveTime::parse_from_str(value, "%H:%M")
                        .map_err(|_| format!("Invalid {key}. Expected HH:MM (24-hour)."))?;
                }
            }
        }
        Ok(Value::Object(args))
    }
}
