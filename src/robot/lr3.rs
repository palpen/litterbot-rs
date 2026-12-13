use super::api::{LR3, activities, insights, timestamp, url};
use super::*;
use chrono::{TimeZone, Timelike};
use chrono_tz::Tz;
use reqwest::Url;

impl Robot {
    pub(super) fn lr3_sleep_timestamp(
        &self,
        start: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let timezone = self
            .timezone()
            .and_then(|tz| tz.parse::<Tz>().ok())
            .ok_or_else(|| Error::Invalid("LR3 local time requires an IANA timezone".into()))?;
        let today = now.with_timezone(&timezone).date_naive();
        let start = match start {
            Some(value) => value,
            None => {
                let previous = timestamp(&self.data["sleepModeTime"])
                    .ok_or_else(|| Error::Invalid("Missing LR3 sleep start time".into()))?
                    .with_timezone(&timezone);
                i64::from(previous.hour() * 60 + previous.minute())
            }
        };
        let local = today
            .and_hms_opt((start / 60) as u32, (start % 60) as u32, 0)
            .ok_or_else(|| Error::Invalid("Invalid LR3 local time".into()))?;
        timezone
            .from_local_datetime(&local)
            .single()
            .map(|value| value.timestamp())
            .ok_or_else(|| {
                Error::Invalid("LR3 sleep time is ambiguous or absent on this date".into())
            })
    }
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
                        let start = schedule::minutes(args, "start_time")?;
                        if enabled || start.is_some() {
                            payload["sleepModeTime"] =
                                json!(self.lr3_sleep_timestamp(start, Utc::now())?);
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
                if op == "set_sleep_mode" {
                    let actual = self.fetch_snapshot(s).await?;
                    let confirmed = schedule::lr3_enabled(&actual["sleepModeActive"])
                        == payload["sleepModeEnable"].as_bool()
                        && (payload["sleepModeTime"].is_null()
                            || actual["sleepModeTime"] == payload["sleepModeTime"]);
                    self.update(actual)?;
                    if !confirmed {
                        return Err(Error::Protocol(
                            "Sleep schedule requested but not confirmed".into(),
                        ));
                    }
                    return Ok(json!(true));
                }
                self.update(response)?;
                return Ok(json!(match op {
                    "set_name" => self.name() == args["name"],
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
