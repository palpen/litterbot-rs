use super::api::{LR4, activities, graphql, insights, timestamp};
use super::queries::*;
use super::*;
use chrono::{SecondsFormat, Timelike};

impl Robot {
    async fn lr4_command(&self, s: &Session, command: &str, value: Option<Value>) -> Result<()> {
        let mut vars = json!({"serial":self.serial(),"command":command});
        if let Some(v) = value {
            vars["value"] = json!(v.to_string());
        }
        let result = graphql(
            s,
            LR4,
            LR4_DISPATCH_COMMAND,
            vars,
            "sendLitterRobot4Command",
        )
        .await?;
        if let Some(message) = result.as_str().filter(|v| v.contains("Error")) {
            return Err(Error::Invalid(message.into()));
        }
        Ok(())
    }
    pub(super) async fn lr4_execute(
        &mut self,
        s: &Session,
        op: &str,
        args: &Value,
    ) -> Result<Value> {
        let serial = json!({"serial":self.serial()});
        let (command, value) = match op {
            "start_cleaning" => ("cleanCycle", None),
            "reset_robot" | "reset" => ("shortResetPress", None),
            "set_power_status" => (
                if bool_arg(args, "enabled")? {
                    "powerOn"
                } else {
                    "powerOff"
                },
                None,
            ),
            "set_panel_lockout" => (
                if bool_arg(args, "enabled")? {
                    "keyPadLockOutOn"
                } else {
                    "keyPadLockOutOff"
                },
                None,
            ),
            "set_night_light" => (
                if bool_arg(args, "enabled")? {
                    "nightLightModeAuto"
                } else {
                    "nightLightModeOff"
                },
                None,
            ),
            "set_night_light_mode" => (
                match light_mode(args)? {
                    "Auto" => "nightLightModeAuto",
                    "On" => "nightLightModeOn",
                    _ => "nightLightModeOff",
                },
                None,
            ),
            "set_night_light_brightness" => {
                brightness(args)?;
                (
                    "setNightLightValue",
                    Some(json!({"nightLightPower":args["brightness"]})),
                )
            }
            "set_panel_brightness" => (
                match brightness(args)? {
                    "High" => "panelBrightnessHigh",
                    "Medium" => "panelBrightnessMed",
                    _ => "panelBrightnessLow",
                },
                None,
            ),
            "set_wait_time" => (
                "setClumpTime",
                Some(json!({"clumpTime":wait_time(args,&[3,7,15,25,30])?})),
            ),
            "set_name" => {
                let name = str_arg(args, "name")?;
                let result = graphql(
                    s,
                    LR4,
                    LR4_SET_NAME,
                    json!({"serial":self.serial(),"name":name}),
                    "updateLitterRobot4",
                )
                .await?;
                self.update(result)?;
                return Ok(json!(self.name() == name));
            }
            "set_sleep_mode" => {
                let schedule = schedule::schedule_update(self, args)?;
                let days=schedule::DAYS.iter().map(|name|{
                    let d=&schedule[*name];json!({"sleepMinutes":d["sleepTime"],"wakeMinutes":d["wakeTime"],"enabled":d["isEnabled"]})
                }).collect::<Vec<_>>();
                self.lr4_command(s, "setSleepWakeTimes", Some(json!({"days":days})))
                    .await?;
                self.update(json!({"weekdaySleepModeEnabled":schedule}))?;
                return Ok(json!(true));
            }
            "toggle_hopper" => {
                let removed = bool_arg(args, "is_removed")?;
                let data = graphql(
                    s,
                    LR4,
                    LR4_TOGGLE_HOPPER,
                    json!({"serial":self.serial(),"isRemoved":removed}),
                    "toggleHopper",
                )
                .await?;
                let ok = data["success"] == true;
                if ok {
                    self.update(json!({"isHopperRemoved":removed,"hopperStatus":if removed{"DISABLED"}else{"ENABLED"}}))?;
                }
                return Ok(json!(ok));
            }
            "get_activity_history" => {
                let mut vars = json!({"serial":self.serial(),"limit":positive_arg(args,"limit",100)?,"consumer":"app"});
                if !args["start"].is_null() {
                    let mut t = timestamp(&args["start"])
                        .ok_or_else(|| Error::Invalid("Invalid activity start timestamp".into()))?;
                    if t.nanosecond() > 0 {
                        t = t.with_nanosecond(0).unwrap() + Duration::seconds(1);
                    }
                    vars["startTimestamp"] = json!(t.format("%Y-%m-%d %H:%M:%S").to_string());
                }
                let data = graphql(
                    s,
                    LR4,
                    LR4_GET_ACTIVITY_HISTORY,
                    vars,
                    "getLitterRobot4Activity",
                )
                .await?;
                return activities(&data, |a| {
                    let key = a["value"].as_str().unwrap_or("");
                    let act = status_maps::lr4_activity_status(key).unwrap_or(key);
                    let value = display(&a["actionValue"]);
                    match key {
                        "catWeight" => format!("{act}: {value} lbs"),
                        "odometerCleanCycles" | "litterHopperDispensed" => {
                            format!("{act}: {value}")
                        }
                        _ => status_maps::status_message(act).unwrap_or(act).to_string(),
                    }
                });
            }
            "get_insight" => {
                let start = Duration::try_days(positive_arg(args, "days", 30)?)
                    .and_then(|span| Utc::now().checked_sub_signed(span))
                    .ok_or_else(|| Error::Invalid("days is out of range".into()))?;
                let data=graphql(s,LR4,LR4_GET_INSIGHT,json!({"serial":self.serial(),"startTimestamp":start.to_rfc3339_opts(SecondsFormat::Micros,true),"timezoneOffset":args["timezone_offset"]}),"getLitterRobot4Insights").await?;
                return insights(&data, "numberOfCycles");
            }
            "get_firmware_details" | "has_firmware_update" | "get_latest_firmware" => {
                let cached = self
                    .firmware_cache
                    .as_ref()
                    .filter(|(time, _)| {
                        args["force_check"] != true && *time + Duration::minutes(15) > Utc::now()
                    })
                    .map(|(_, v)| v.clone());
                let details = if let Some(v) = cached {
                    v
                } else {
                    let v = graphql(
                        s,
                        LR4,
                        LR4_GET_FIRMWARE_DETAILS,
                        serial,
                        "litterRobot4CompareFirmwareVersion",
                    )
                    .await?;
                    self.firmware_cache = Some((Utc::now(), v.clone()));
                    v
                };
                if op == "has_firmware_update" {
                    return Ok(json!(
                        details
                            .as_object()
                            .is_some_and(|d| d.values().any(|v| v == true))
                    ));
                }
                if op == "get_latest_firmware" {
                    let v = &details["latestFirmware"];
                    return Ok(json!(format!(
                        "ESP: {} / PIC: {} / TOF: {}",
                        display(&v["espFirmwareVersion"]),
                        display(&v["picFirmwareVersion"]),
                        display(&v["laserBoardFirmwareVersion"])
                    )));
                }
                return Ok(details);
            }
            "update_firmware" => {
                let result = graphql(
                    s,
                    LR4,
                    LR4_UPDATE_FIRMWARE,
                    serial,
                    "litterRobot4TriggerFirmwareUpdate",
                )
                .await?;
                return Ok(json!(result["isUpdateTriggered"] == true));
            }
            _ => return Err(self.unsupported(op)),
        };
        self.lr4_command(s, command, value).await?;
        Ok(json!(true))
    }
}
