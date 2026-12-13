use super::api::{LR5, activities, url};
use super::status::extend;
use super::*;

pub(super) fn rgb(value: &Value) -> Result<[u8; 3]> {
    let invalid = || Error::Invalid("color must be RGB, #RGB, #RRGGBB, or #RRGGBBAA".into());
    if let Some(values) = value.as_array() {
        if values.len() != 3 {
            return Err(invalid());
        }
        let channel = |i: usize| {
            values[i]
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(invalid)
        };
        return Ok([channel(0)?, channel(1)?, channel(2)?]);
    }
    let raw = value.as_str().ok_or_else(invalid)?.trim_start_matches('#');
    if !raw.bytes().all(|b| b.is_ascii_hexdigit()) || !matches!(raw.len(), 3 | 6 | 8) {
        return Err(invalid());
    }
    let expanded = if raw.len() == 3 {
        raw.chars().flat_map(|c| [c, c]).collect()
    } else {
        raw.to_owned()
    };
    let byte = |i| u8::from_str_radix(&expanded[i..i + 2], 16).map_err(|_| invalid());
    Ok([byte(0)?, byte(2)?, byte(4)?])
}
fn percent(args: &Value, key: &str) -> Result<i64> {
    let value = int_arg(args, key)?;
    if (0..=100).contains(&value) {
        Ok(value)
    } else {
        Err(Error::Invalid(format!("{key} must be 0 through 100")))
    }
}
impl Robot {
    pub(super) async fn lr5_execute(
        &mut self,
        s: &Session,
        op: &str,
        args: &Value,
    ) -> Result<Value> {
        let path = url(LR5, &["robots", self.serial()])?;
        let payload = match op {
            "start_cleaning" | "set_power_status" | "reset_robot" | "reset"
            | "reset_waste_drawer" | "change_filter" | "set_privacy_mode" => {
                let command = match op {
                    "start_cleaning" => "CLEAN_CYCLE",
                    "reset_robot" | "reset" => "REMOTE_RESET",
                    "reset_waste_drawer" => "RESET_WASTE_LEVEL",
                    "change_filter" => "CHANGE_FILTER",
                    "set_privacy_mode" => {
                        if bool_arg(args, "enabled")? {
                            "PRIVACY_MODE_ON"
                        } else {
                            "PRIVACY_MODE_OFF"
                        }
                    }
                    _ => {
                        if bool_arg(args, "enabled")? {
                            "POWER_ON"
                        } else {
                            "POWER_OFF"
                        }
                    }
                };
                s.request(
                    "POST",
                    url(LR5, &["robots", self.serial(), "commands"])?.as_str(),
                    Some(&json!({"type":command})),
                    &[],
                )
                .await?;
                return Ok(json!(true));
            }
            "set_name" => json!({"name":str_arg(args,"name")?}),
            "set_wait_time" => {
                json!({"litterRobotSettings":{"cycleDelay":wait_time(args,&[3,7,15,25,30])?}})
            }
            "set_panel_lockout" => {
                json!({"panelSettings":{"isKeypadLocked":bool_arg(args,"enabled")?}})
            }
            "set_panel_brightness" => {
                json!({"panelSettings":{"displayIntensity":brightness(args)?}})
            }
            "set_night_light" => {
                json!({"nightLightSettings":{"mode":if bool_arg(args,"enabled")?{"On"}else{"Off"}}})
            }
            "set_night_light_mode" => json!({"nightLightSettings":{"mode":light_mode(args)?}}),
            "set_night_light_brightness" => {
                json!({"nightLightSettings":{"brightness":percent(args,"brightness")?}})
            }
            "set_night_light_settings" => {
                let mut v = json!({});
                if !args["mode"].is_null() {
                    v["mode"] = json!(light_mode(args)?);
                }
                if !args["brightness"].is_null() {
                    v["brightness"] = json!(percent(args, "brightness")?);
                }
                if !args["color"].is_null() {
                    let [r, g, b] = rgb(&args["color"])?;
                    v["color"] = json!(format!("#{r:02X}{g:02X}{b:02X}"));
                }
                if v == json!({}) {
                    return Err(Error::Invalid(
                        "Supply a night light mode, brightness, or color".into(),
                    ));
                }
                json!({"nightLightSettings":v})
            }
            "set_volume" => json!({"soundSettings":{"volume":percent(args,"volume")?}}),
            "set_camera_audio" => {
                return Ok(json!(
                    self.set_camera_audio(s, bool_arg(args, "enabled")?).await?
                ));
            }
            "set_sleep_mode" => json!({"sleepSchedules":schedule::schedule_update(self,args)?}),
            "get_activity_history" | "get_activities" => {
                let mut path = url(LR5, &["robots", self.serial(), "activities"])?;
                if op == "get_activity_history" || !args["limit"].is_null() {
                    path.query_pairs_mut()
                        .append_pair("limit", &positive_arg(args, "limit", 100)?.to_string());
                }
                if !args["offset"].is_null() {
                    let offset = args["offset"]
                        .as_u64()
                        .ok_or_else(|| Error::Invalid("offset must be nonnegative".into()))?;
                    path.query_pairs_mut()
                        .append_pair("offset", &offset.to_string());
                }
                if let Some(t) = args["activity_type"].as_str() {
                    path.query_pairs_mut().append_pair("type", t);
                }
                let data = s.request("GET", path.as_str(), None, &[]).await?;
                if !data.is_array() {
                    return Err(unsupported_response("activities"));
                }
                if op == "get_activities" {
                    return Ok(data);
                }
                return activities(&data, |v| display(&v["type"]));
            }
            "reassign_pet_visit" => {
                let event = str_arg(args, "event_id")?;
                if event.is_empty() {
                    return Err(Error::Invalid("event_id must be nonempty".into()));
                }
                let mut body = json!({"eventId":event});
                for (key, wire) in [("from_pet_id", "fromPetId"), ("to_pet_id", "toPetId")] {
                    if let Some(id) = args[key].as_str().filter(|s| !s.is_empty()) {
                        body[wire] = json!(id);
                    }
                }
                if body.as_object().unwrap().len() == 1 {
                    return Err(Error::Invalid("Supply from_pet_id or to_pet_id".into()));
                }
                return s
                    .request(
                        "PATCH",
                        url(LR5, &["robots", self.serial(), "activities"])?.as_str(),
                        Some(&body),
                        &[],
                    )
                    .await;
            }
            "get_firmware_details" => {
                return Ok(
                    json!({"latestFirmware":{"espFirmwareVersion":self.version5("wifiVersion","espFirmwareVersion"),"mcuFirmwareVersion":self.version5("mcuVersion","stmFirmwareVersion")}}),
                );
            }
            "get_latest_firmware" => {
                let parts = [
                    ("ESP", "wifiVersion", "espFirmwareVersion"),
                    ("MCU", "mcuVersion", "stmFirmwareVersion"),
                ]
                .iter()
                .filter_map(|(l, k, f)| Some(format!("{l}: {}", display(self.version5(k, f)?))))
                .collect::<Vec<_>>();
                return Ok(json!((!parts.is_empty()).then(|| parts.join(" / "))));
            }
            "has_firmware_update" => return Ok(json!(false)),
            _ => return Err(self.unsupported(op)),
        };
        s.request("PATCH", path.as_str(), Some(&payload), &[])
            .await?;
        for (k, v) in payload.as_object().unwrap() {
            if self.data[k].is_object() && v.is_object() {
                extend(&mut self.data[k], v.clone());
            } else {
                self.data[k] = v.clone();
            }
        }
        Ok(json!(true))
    }
}
