use super::status_maps::*;
use super::*;
use chrono_tz::Tz;

const LIGHT_MODES: &[&str] = &["OFF", "ON", "AUTO"];
const LITTER_STATES: &[&str] = &["OVERFILL", "OPTIMAL", "REFILL", "LOW", "EMPTY"];
const HOPPER_STATES: &[&str] = &[
    "ENABLED",
    "DISABLED",
    "MOTOR_FAULT_SHORT",
    "MOTOR_OT_AMPS",
    "MOTOR_DISCONNECTED",
    "EMPTY",
    "LITTER_LOW",
    "READY",
    "JAMMED",
    "OFFLINE",
];
const WIFI_STATES: &[&str] = &[
    "NONE",
    "OFF",
    "OFF_WAITING",
    "OFF_CONNECTED",
    "OFF_FAULT",
    "HOTSPOT_WAITING",
    "HOTSPOT_CONNECTED",
    "HOTSPOT_FAULT",
    "ROUTER_WAITING",
    "ROUTER_CONNECTED",
    "ROUTER_FAULT",
];

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn fmt_value(v: &Value) -> String {
    if v.is_null() {
        "None".into()
    } else {
        display(v)
    }
}
fn enum_name(v: &Value, names: &[&str]) -> Value {
    json!(names.iter().find(|n| n.eq_ignore_ascii_case(text(v))))
}
pub(super) fn fault(v: &Value) -> String {
    let raw = text(v).trim();
    if raw.is_empty() {
        return "NONE".into();
    }
    let mut norm = String::new();
    let pascal_case = !raw.contains('_') && raw.chars().any(|c| c.is_ascii_lowercase());
    for c in raw.chars() {
        if pascal_case && c.is_ascii_uppercase() && !norm.is_empty() {
            norm.push('_');
        }
        norm.push(c.to_ascii_uppercase());
    }
    let n = norm.trim_start_matches("MTR_").trim_start_matches("MOTOR_");
    let n = if n == "NONE" || n.starts_with("FAULT_") {
        n.into()
    } else {
        format!("FAULT_{n}")
    };
    match n.as_str() {
        "NONE"
        | "FAULT_CLEAR"
        | "FAULT_TIMEOUT"
        | "FAULT_DISCONNECT"
        | "FAULT_UNDERVOLTAGE"
        | "FAULT_OVERTORQUE_AMP"
        | "FAULT_OVERTORQUE_SLOPE"
        | "FAULT_PINCH"
        | "FAULT_ALL_SENSORS" => n,
        _ => "FAULT_UNKNOWN".into(),
    }
}
fn level(v: Option<i64>) -> Value {
    json!(match v {
        Some(25) => Some("LOW"),
        Some(50) => Some("MEDIUM"),
        Some(100) => Some("HIGH"),
        _ => None,
    })
}

impl Robot {
    /// Whether the device is still registered with Whisker.
    pub fn is_onboarded(&self) -> bool {
        match self.family {
            Family::FeederRobot => flag(&self.data["state"]["info"]["onBoarded"]),
            _ => self.data["isOnboarded"] == true,
        }
    }

    pub fn is_online(&self) -> bool {
        match self.family {
            Family::LitterRobot3 => {
                matches!(self.power_status(), "AC" | "DC") && self.data["unitStatus"] != "OFFLINE"
            }
            Family::LitterRobot4 => flag(&self.data["isOnline"]),
            Family::LitterRobot5 => flag(&self.data["state"]["isOnline"]),
            Family::FeederRobot => flag(&self.data["state"]["info"]["online"]),
        }
    }
    pub fn is_on(&self) -> bool {
        match self.family {
            Family::LitterRobot3 => self.is_online(),
            Family::LitterRobot4 => self.data["unitPowerStatus"] == "ON",
            Family::LitterRobot5 => self.data["state"]["powerStatus"] == "On",
            Family::FeederRobot => flag(&self.data["state"]["info"]["power"]),
        }
    }
    pub fn power_status(&self) -> &str {
        match self.family {
            Family::LitterRobot3 => self.data["powerStatus"].as_str().unwrap_or("NC"),
            Family::LitterRobot4 => self.data["unitPowerType"].as_str().unwrap_or("NC"),
            Family::LitterRobot5 => self.data["state"]["powerStatus"].as_str().unwrap_or("NC"),
            Family::FeederRobot => {
                let s = &self.data["state"]["info"];
                if flag(&s["acPower"]) {
                    "AC"
                } else if flag(&s["dcPower"]) {
                    "DC"
                } else {
                    "NC"
                }
            }
        }
    }
    pub fn cycle_count(&self) -> i64 {
        let field = match self.family {
            Family::LitterRobot3 => &self.data["cycleCount"],
            Family::LitterRobot5 => &self.data["state"]["odometerCleanCycles"],
            _ => &self.data["odometerCleanCycles"],
        };
        integer(field).unwrap_or(0)
    }
    pub fn cycle_capacity(&self) -> i64 {
        if self.family == Family::LitterRobot3 {
            let min = self.cycle_count().saturating_add(self.minimum_cycles_left);
            if self.minimum_cycles_left < 3 {
                return min;
            }
            return integer(&self.data["cycleCapacity"]).unwrap_or(30).max(min);
        }
        integer(&self.data["DFINumberOfCycles"]).unwrap_or(30)
    }
    pub fn is_waste_drawer_full(&self) -> bool {
        match self.family {
            Family::LitterRobot3 => {
                (flag(&self.data["isDFITriggered"]) && self.cycle_count() > 9)
                    || self.minimum_cycles_left < 3
            }
            Family::LitterRobot4 => flag(&self.data["isDFIFull"]),
            Family::LitterRobot5 => flag(&self.data["state"]["isDrawerFull"]),
            Family::FeederRobot => false,
        }
    }
    pub fn waste_drawer_level(&self) -> f64 {
        match self.family {
            Family::LitterRobot3 => {
                if self.cycle_capacity() == 0 {
                    100.0
                } else {
                    (self.cycle_count() as f64 / self.cycle_capacity() as f64 * 1000.0).round()
                        / 10.0
                }
            }
            Family::LitterRobot4 => number(&self.data["DFILevelPercent"]),
            Family::LitterRobot5 => number(&self.data["state"]["dfiLevelPercent"]),
            Family::FeederRobot => 0.0,
        }
    }
    pub fn status_code(&self) -> Option<&str> {
        let code = self.reported_code()?;
        if code == "RDY" {
            if self.is_waste_drawer_full() {
                return Some("DFS");
            }
            if let Some(reason) = self.conflicting_status() {
                return Some(reason);
            }
        }
        Some(code)
    }
    fn reported_code(&self) -> Option<&str> {
        let d = &self.data;
        match self.family {
            Family::FeederRobot => None,
            Family::LitterRobot3 => d["unitStatus"].as_str(),
            Family::LitterRobot4 => {
                if !self.is_online() {
                    return Some("OFFLINE");
                }
                if !self.is_on() {
                    return Some("OFF");
                }
                let display = text(&d["displayCode"]);
                let state = lr4_fault_display_code_status(display)
                    .or_else(|| lr4_cycle_state_status(text(&d["robotCycleState"])))
                    .or_else(|| lr4_lr4_status(text(&d["robotStatus"])));
                if state == Some("RDY") {
                    return lr4_display_code_status(display).or(state);
                }
                state.or_else(|| d["robotStatus"].as_str())
            }
            Family::LitterRobot5 => {
                if !self.is_online() {
                    return Some("OFFLINE");
                }
                let s = &d["state"];
                if s["powerStatus"] == "Off" {
                    return Some("OFF");
                }
                let mapped = lr5_cycle_state_status(
                    s["cycleState"]
                        .as_str()
                        .or_else(|| s["robotCycleState"].as_str())
                        .unwrap_or(""),
                )
                .or_else(|| lr5_lr5_state(text(&s["state"])))
                .or_else(|| lr5_display_code_status(text(&s["displayCode"])))
                .or_else(|| lr5_status_indicator(text(&s["statusIndicator"]["type"])));
                if mapped.is_some() {
                    return mapped;
                }
                let raw = s["status"].as_str().or_else(|| s["robotStatus"].as_str())?;
                let upper = raw.trim().to_ascii_uppercase();
                let fallback = match upper.as_str() {
                    "READY" | "IDLE" => Some("RDY"),
                    s if s.contains("CLEAN") || s.contains("DUMP") => Some("CCP"),
                    s if s.contains("CAT") => Some("CD"),
                    s if s.contains("POWER") && s.contains("UP") => Some("PWRU"),
                    s if s.contains("POWER") => Some("PWRD"),
                    s if s.contains("OFF") => Some("OFF"),
                    _ => None,
                };
                lr4_lr4_status(raw)
                    .or(fallback)
                    .or_else(|| s["status"].as_str())
            }
        }
    }
    pub fn status_text(&self) -> &str {
        self.status_code()
            .and_then(status_message)
            .unwrap_or("Unknown")
    }
    pub fn wait_minutes(&self) -> i64 {
        self.reported_wait()
            .unwrap_or(if self.family == Family::FeederRobot {
                0
            } else {
                7
            })
    }
    fn reported_wait(&self) -> Option<i64> {
        match self.family {
            Family::LitterRobot3 => self.data["cleanCycleWaitTimeMinutes"]
                .as_str()
                .and_then(|s| i64::from_str_radix(s, 16).ok()),
            Family::LitterRobot4 => integer(&self.data["cleanCycleWaitTime"]),
            Family::LitterRobot5 => integer(&self.data["litterRobotSettings"]["cycleDelay"]),
            Family::FeederRobot => None,
        }
    }
    pub(super) fn version5(&self, key: &str, fallback: &str) -> Option<&Value> {
        let s = &self.data["state"];
        let val = s["firmwareVersions"]
            .get(key)
            .filter(|v| !v.is_null())
            .or_else(|| s.get(fallback))?;
        if val.is_object() {
            val.get("value")
        } else {
            Some(val)
        }
    }
    pub fn firmware(&self) -> Option<String> {
        let d = &self.data;
        match self.family {
            Family::LitterRobot3 => None,
            Family::FeederRobot => Some(fmt_value(&d["state"]["info"]["fwVersion"])),
            Family::LitterRobot4 => Some(format!(
                "ESP: {} / PIC: {} / TOF: {}",
                fmt_value(&d["espFirmware"]),
                fmt_value(&d["picFirmwareVersion"]),
                fmt_value(&d["laserBoardFirmwareVersion"])
            )),
            Family::LitterRobot5 => Some(
                [
                    ("wifiVersion", "espFirmwareVersion", "ESP"),
                    ("mcuVersion", "stmFirmwareVersion", "MCU"),
                    ("cameraVersion", "", "CAM"),
                    ("edgeVersion", "", "EDGE"),
                    ("aiVersion", "", "AI"),
                ]
                .iter()
                .filter_map(|(k, f, l)| Some(format!("{l}: {}", display(self.version5(k, f)?))))
                .collect::<Vec<_>>()
                .join(" / "),
            ),
        }
    }
    /// Normalized telemetry with model-specific fields. Original API values remain in data.
    pub fn status(&self) -> Value {
        let mut result = json!({
            "id": self.id(),
            "name": self.name(),
            "serial": self.serial(),
            "model": self.model(),
            "is_on": self.is_on(),
            "is_online": self.is_online(),
            "power_status": self.power_status(),
            "timezone": self.timezone(),
            "firmware": self.firmware()
        });
        match self.family {
            Family::FeederRobot => self.feeder_status(&mut result),
            family => {
                extend(&mut result, self.litter_box_status());
                let specific = match family {
                    Family::LitterRobot3 => self.lr3_status(),
                    Family::LitterRobot4 => self.lr4_status(),
                    _ => self.lr5_status(),
                };
                extend(&mut result, specific);
            }
        }
        result
    }

    fn litter_box_status(&self) -> Value {
        let data = &self.data;
        let schedule = self.sleep_schedule();
        let tz: Tz = self
            .timezone()
            .and_then(|name| name.parse().ok())
            .unwrap_or(Tz::UTC);
        let now = Utc::now().with_timezone(&tz);
        let window = schedule.as_ref().and_then(|s| s.window(now));
        let enabled = match self.family {
            Family::LitterRobot3 => schedule::lr3_enabled(&data["sleepModeActive"]),
            _ => schedule
                .as_ref()
                .filter(|s| !s.days.is_empty())
                .map(SleepSchedule::enabled),
        };
        let sleeping = match self.family {
            Family::LitterRobot3 => window.is_some_and(|(start, end)| start <= now && now < end),
            Family::LitterRobot4 => data["sleepStatus"].as_str().unwrap_or("WAKE") != "WAKE",
            _ => flag(&data["state"]["isSleeping"]),
        };
        let drawer_level = match self.family {
            Family::LitterRobot4 => data.get("DFILevelPercent").cloned().unwrap_or(json!(0)),
            Family::LitterRobot5 => data["state"]
                .get("dfiLevelPercent")
                .cloned()
                .unwrap_or(json!(0.0)),
            _ => json!(self.waste_drawer_level()),
        };
        json!({
            "status": self.status_text(),
            "status_code": self.status_code(),
            "waste_drawer_level": drawer_level,
            "is_waste_drawer_full": self.is_waste_drawer_full(),
            "cycle_capacity": self.cycle_capacity(),
            "cycle_count": self.cycle_count(),
            "clean_cycle_wait_time_minutes": self.reported_wait(),
            "is_sleeping": sleeping,
            "sleep_mode_enabled": enabled,
            "sleep_schedule": schedule.as_ref().map(SleepSchedule::entries),
            "sleep_mode_start_time": window.map(|w| w.0.format("%H:%M").to_string()),
            "sleep_mode_end_time": window.map(|w| w.1.format("%H:%M").to_string()),
            "is_onboarded": self.is_onboarded()
        })
    }

    fn lr3_status(&self) -> Value {
        let data = &self.data;
        json!({
            "panel_lock_enabled": boolean(&data["panelLockActive"]),
            "night_light_mode_enabled": boolean(&data["nightLightActive"]),
            "is_drawer_full_indicator_triggered": flag(&data["isDFITriggered"]),
            "last_seen": api::timestamp(&data["lastSeen"]),
            "setup_date": api::timestamp(&data["setupDate"]),
            "cycles_after_drawer_full": integer(&data["cyclesAfterDrawerFull"]).unwrap_or(0)
        })
    }

    fn lr4_status(&self) -> Value {
        let data = &self.data;
        let brightness = integer(&data["nightLightBrightness"]).unwrap_or(0);
        // Firmware versions disagree about which of these fields holds the configured value.
        let panel_level =
            integer(&data["panelBrightnessLow"]).max(integer(&data["panelBrightnessHigh"]));
        json!({
            "panel_lock_enabled": boolean(&data["isKeypadLockout"]),
            "panel_brightness": level(panel_level),
            "night_light_mode": enum_name(&data["nightLightMode"], LIGHT_MODES),
            "night_light_mode_enabled": enum_name(&data["nightLightMode"], LIGHT_MODES).as_str().map(|m| m != "OFF"),
            "night_light_brightness": integer(&data["nightLightBrightness"]),
            "night_light_level": level(Some(brightness)),
            "globe_motor_fault_status": fault(&data["globeMotorFaultStatus"]),
            "globe_motor_retract_fault_status": fault(&data["globeMotorRetractFaultStatus"]),
            "is_hopper_removed": flag(&data["isHopperRemoved"]),
            "hopper_status": enum_name(&data["hopperStatus"], HOPPER_STATES),
            "is_laser_dirty": flag(&data["isLaserDirty"]),
            "litter_level": number(&data["litterLevelPercentage"]) * 100.0,
            "litter_level_calculated": self.litter_level_calculated(),
            "litter_level_state": enum_name(&data["litterLevelState"], LITTER_STATES),
            "pet_weight": number(&data["catWeight"]),
            "last_seen": api::timestamp(&data["lastSeen"]),
            "setup_date": api::timestamp(&data["setupDateTime"]),
            "is_drawer_full_indicator_triggered": flag(&data["isDFIFull"]),
            "cycles_after_drawer_full": integer(&data["DFIFullCounter"]).unwrap_or(0),
            "firmware_update_triggered": flag(&data["isFirmwareUpdateTriggered"]),
            "firmware_update_status": data["firmwareUpdateStatus"].as_str().unwrap_or("UNKNOWN"),
            "scoops_saved_count": integer(&data["scoopsSavedCount"]).unwrap_or(0),
            "usb_fault_status": enum_name(&data["USBFaultStatus"], &["NONE","CLEAR","SET"]),
            "surface_type": enum_name(&data["surfaceType"], &["TILE","CARPET","UNKNOWN"]),
            "wifi_mode_status": enum_name(&data["wifiModeStatus"], WIFI_STATES)
        })
    }

    fn lr5_status(&self) -> Value {
        let data = &self.data;
        let state = &data["state"];
        let panel = &data["panelSettings"];
        let light = &data["nightLightSettings"];
        let sound = &data["soundSettings"];
        let brightness = integer(&light["brightness"]).unwrap_or(0);
        let mut intensity = enum_name(&panel["displayIntensity"], &["LOW", "MEDIUM", "HIGH"]);
        if intensity.is_null() {
            intensity = level(integer(&panel["brightness"]));
        }
        let indicator = &state["hopperStatusIndicator"];
        let hopper = indicator
            .get("value")
            .filter(|v| !v.is_null())
            .unwrap_or(&state["hopperStatus"]);
        let hopper_disabled =
            state["isHopperInstalled"] == false || text(hopper).eq_ignore_ascii_case("DISABLED");
        let reported_time =
            |key: &str| api::timestamp(&state[key]).or_else(|| api::timestamp(&data[key]));
        let mut result = json!({
            "panel_lock_enabled": boolean(&panel["isKeypadLocked"]),
            "panel_brightness": intensity,
            "night_light_mode": enum_name(&light["mode"], LIGHT_MODES),
            "night_light_mode_enabled": enum_name(&light["mode"], LIGHT_MODES).as_str().map(|m| m != "OFF"),
            "night_light_brightness": integer(&light["brightness"]),
            "night_light_level": level(Some(brightness)),
            "night_light_color": light["color"],
            "night_light_rgb_color": lr5::rgb(&light["color"]).ok(),
            "globe_motor_fault_status": fault(&state["globeMotorFaultStatus"]),
            "globe_motor_retract_fault_status": fault(&state["globeMotorRetractFaultStatus"]),
            "is_hopper_removed": hopper_disabled,
            "hopper_status": enum_name(hopper, HOPPER_STATES),
            "hopper_status_text": indicator["title"],
            "hopper_fault": state["hopperFault"],
            "litter_level": number(&state["litterLevelPercent"]),
            "litter_level_calculated": self.litter_level_calculated(),
            "litter_level_state": enum_name(&state["globeLitterLevelIndicator"], LITTER_STATES),
            "pet_weight": number(&state["weightSensor"]) / 100.0,
            "last_seen": reported_time("lastSeen"),
            "setup_date": reported_time("setupDateTime"),
            "is_drawer_full_indicator_triggered": integer(&state["dfiFullCounter"]).unwrap_or(0) > 0,
            "cycles_after_drawer_full": integer(&data["DFIFullCounter"]).unwrap_or(0),
            "firmware_update_triggered": flag(&data["isFirmwareUpdateTriggered"]),
            "firmware_update_status": state["espUpdateStatus"].as_str().or_else(|| state["firmwareUpdateStatus"].as_str()).unwrap_or("UNKNOWN"),
            "stm_update_status": state["stmUpdateStatus"].as_str().unwrap_or("UNKNOWN"),
            "is_pro": data["type"] == "LR5_PRO",
            "privacy_mode": state["privacyMode"].as_str(),
            "sound_volume": integer(&sound["volume"]).unwrap_or(0),
            "camera_audio_enabled": data.get("cameraAudioEnabled").unwrap_or(&sound["cameraAudioEnabled"]).as_bool(),
            "camera_audio_verified_at": data["cameraAudioVerifiedAt"].as_str(),
            "camera_audio_pending": data["cameraAudioPending"].as_bool(),
            "next_filter_replacement_date": api::timestamp(&data["nextFilterReplacementDate"]).map(api::datetime_str),
            "is_smart_weight_enabled": flag(&data["litterRobotSettings"]["isSmartWeightEnabled"])
        });
        for (property, key) in [
            ("wifi_rssi", "wifiRssi"),
            ("odometer_empty_cycles", "odometerEmptyCycles"),
            ("odometer_filter_cycles", "odometerFilterCycles"),
            ("odometer_power_cycles", "odometerPowerCycles"),
            (
                "last_reset_odometer_clean_cycles",
                "lastResetOdometerCleanCycles",
            ),
            ("optimal_litter_level", "optimalLitterLevel"),
            ("scoops_saved_count", "scoopsSaved"),
        ] {
            result[property] = json!(integer(&state[key]).unwrap_or(0));
        }
        for (property, key) in [
            ("is_laser_dirty", "isLaserDirty"),
            ("is_gas_sensor_fault_detected", "isGasSensorFaultDetected"),
            ("is_bonnet_removed", "isBonnetRemoved"),
            ("is_drawer_removed", "isDrawerRemoved"),
            ("is_night_light_on", "isNightLightOn"),
            ("is_usb_fault_detected", "isUsbFaultDetected"),
            ("extended_scale_activity", "extendedScaleActivity"),
            ("is_firmware_updating", "isFirmwareUpdating"),
        ] {
            result[property] = json!(flag(&state[key]));
        }
        for (property, key) in [
            ("cycle_type", "cycleType"),
            ("cat_detect", "catDetect"),
            ("pinch_status", "pinchStatus"),
        ] {
            result[property] = json!(text(&state[key]));
        }
        result
    }

    pub fn litter_level_calculated(&self) -> f64 {
        let mut measurement = self.litter_measurement;
        if self.measurement_expires.is_some_and(|t| t < Utc::now()) {
            let (cleaning, current) = self.litter_sensor();
            if !cleaning {
                measurement = current;
            }
        }
        ((100.0 - (measurement as f64 - 440.0) / 0.6) / 10.0)
            .round_ties_even()
            .max(0.0)
            * 10.0
    }

    pub fn summary(&self) -> Value {
        self.status()
    }
}
pub(super) fn extend(out: &mut Value, extra: Value) {
    if let (Some(out), Value::Object(fields)) = (out.as_object_mut(), extra) {
        out.extend(fields);
    }
}
