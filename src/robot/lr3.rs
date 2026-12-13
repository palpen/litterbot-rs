use super::api::{LR3, activities, insights, timestamp, url};
use super::*;
use chrono::Timelike;
use reqwest::Url;

impl Robot {
    pub(super) fn lr3_url(&self, s: &Session, subpath: &[&str]) -> Result<Url> {
        let id = self.id();
        let user = s.user_id()?;
        let mut segments = vec!["users", user.as_str(), "robots", id.as_str()];
        segments.extend(subpath);
        url(LR3, &segments)
    }
    pub(super) async fn lr3_execute(
        &mut self,
        s: &Session,
        op: &str,
        args: &Value,
    ) -> Result<Value> {
        let command = match op {
            "start_cleaning" => "C".to_owned(),
            "reset_settings" => "D".to_owned(),
            "set_panel_lockout" | "set_night_light" | "set_power_status" => {
                let prefix = match op {
                    "set_panel_lockout" => "L",
                    "set_night_light" => "N",
                    _ => "P",
                };
                format!("{prefix}{}", i32::from(bool_arg(args, "enabled")?))
            }
            "set_wait_time" => format!("W{:X}", wait_time(args, &[3, 7, 15])?),
            "set_name" | "set_sleep_mode" | "reset_waste_drawer" => {
                let payload = match op {
                    "set_name" => json!({"litterRobotNickname":str_arg(args,"name")?}),
                    "set_sleep_mode" => {
                        if !args["day_of_week"].is_null() {
                            return Err(Error::Invalid("LR3 sleep mode applies every day".into()));
                        }
                        if !args["wake_time"].is_null() {
                            return Err(Error::Invalid(
                                "LR3 sleep mode has an eight-hour duration".into(),
                            ));
                        }
                        let enabled = bool_arg(args, "enabled")?;
                        let mut payload = json!({"sleepModeEnable":enabled});
                        let now = Utc::now();
                        let start = schedule::minutes(args, "start_time")?.or_else(|| {
                            enabled.then(|| {
                                let t = timestamp(&self.data["sleepModeTime"]).unwrap_or(now);
                                i64::from(t.hour() * 60 + t.minute())
                            })
                        });
                        if let Some(start) = start {
                            let t = now
                                .date_naive()
                                .and_hms_opt((start / 60) as u32, (start % 60) as u32, 0)
                                .unwrap()
                                .and_utc();
                            payload["sleepModeTime"] = json!(t.timestamp());
                        }
                        payload
                    }
                    _ => {
                        json!({"cycleCount":0,"cycleCapacity":self.cycle_capacity(),"cyclesAfterDrawerFull":0})
                    }
                };
                let response = s
                    .request("PATCH", self.lr3_url(s, &[])?.as_str(), Some(&payload), &[])
                    .await?;
                self.update(response)?;
                return Ok(json!(match op {
                    "set_name" => self.name() == args["name"],
                    "set_sleep_mode" =>
                        payload["sleepModeTime"].is_null()
                            || self.data["sleepModeTime"] == payload["sleepModeTime"],
                    _ => self.waste_drawer_level() == 0.0,
                }));
            }
            "get_activity_history" => {
                let mut url = self.lr3_url(s, &["activity"])?;
                url.query_pairs_mut()
                    .append_pair("limit", &positive_arg(args, "limit", 100)?.to_string());
                let response = s.request("GET", url.as_str(), None, &[]).await?;
                return activities(&response["activities"], |v| {
                    status_maps::status_message(v["unitStatus"].as_str().unwrap_or(""))
                        .unwrap_or("Unknown")
                        .into()
                });
            }
            "get_insight" => {
                let mut url = self.lr3_url(s, &["insights"])?;
                url.query_pairs_mut()
                    .append_pair("days", &positive_arg(args, "days", 30)?.to_string());
                if !args["timezone_offset"].is_null() {
                    url.query_pairs_mut().append_pair(
                        "timezoneOffset",
                        &int_arg(args, "timezone_offset")?.to_string(),
                    );
                }
                return insights(
                    &s.request("GET", url.as_str(), None, &[]).await?,
                    "cyclesCompleted",
                );
            }
            _ => return Err(self.unsupported(op)),
        };
        s.request(
            "POST",
            self.lr3_url(s, &["dispatch-commands"])?.as_str(),
            Some(&json!({"command":format!("<{command}")})),
            &[],
        )
        .await?;
        Ok(json!(true))
    }
}
