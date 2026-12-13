use super::*;
use chrono::{Datelike, NaiveDate, NaiveTime, TimeZone, Timelike};
use chrono_tz::Tz;

pub(super) const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

#[derive(Clone, Debug)]
pub struct SleepDay {
    /// Sunday = 0.
    pub day: u8,
    pub sleep_time: NaiveTime,
    pub wake_time: NaiveTime,
    pub enabled: bool,
    pub full_day: bool,
}
#[derive(Clone, Debug)]
pub struct SleepSchedule {
    pub days: Vec<SleepDay>,
}

fn time(minutes: i64) -> NaiveTime {
    NaiveTime::from_num_seconds_from_midnight_opt((minutes.rem_euclid(1440) * 60) as u32, 0)
        .unwrap()
}

impl SleepSchedule {
    pub fn enabled(&self) -> bool {
        self.days.iter().any(|d| d.enabled)
    }
    /// An overnight interval belongs to the weekday on which the robot wakes up.
    /// Between intervals, return the next start and the most recent wake time.
    pub fn window(&self, now: DateTime<Tz>) -> Option<(DateTime<Tz>, DateTime<Tz>)> {
        let mut previous = None;
        for offset in -8..=8 {
            let date = now
                .date_naive()
                .checked_add_signed(Duration::days(offset))?;
            let Some(day) = self
                .days
                .iter()
                .find(|d| d.enabled && u32::from(d.day) == date.weekday().num_days_from_sunday())
            else {
                continue;
            };
            let start_date = if day.wake_time < day.sleep_time {
                date.pred_opt()?
            } else {
                date
            };
            let end_date = if day.full_day { date.succ_opt()? } else { date };
            let start = local_time(now.timezone(), start_date, day.sleep_time)?;
            let end = local_time(now.timezone(), end_date, day.wake_time)?;
            if now < start {
                return Some((start, previous.unwrap_or(end)));
            }
            if now <= end {
                return Some((start, end));
            }
            previous = Some(end);
        }
        None
    }
    pub fn active(&self, now: DateTime<Tz>) -> bool {
        self.window(now).is_some_and(|(s, e)| s <= now && now < e)
    }
    pub(super) fn entries(&self) -> Value {
        Value::Array(
            self.days
                .iter()
                .map(|d| {
                    json!({
                        "day": DAYS[usize::from(d.day)].to_uppercase(),
                        "is_enabled": d.enabled,
                        "sleep_time": d.sleep_time.format("%H:%M:%S").to_string(),
                        "wake_time": d.wake_time.format("%H:%M:%S").to_string()
                    })
                })
                .collect(),
        )
    }
}

pub(super) fn local_time(tz: Tz, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Tz>> {
    let naive = date.and_time(time);
    tz.from_local_datetime(&naive).earliest().or_else(|| {
        // Move a nonexistent local time through the daylight-saving transition.
        let before = tz
            .from_local_datetime(&(naive - Duration::hours(3)))
            .earliest()?;
        Some(before + Duration::hours(3))
    })
}

impl Robot {
    pub fn sleep_schedule(&self) -> Option<SleepSchedule> {
        let mut days = Vec::new();
        match self.family {
            Family::FeederRobot => return None,
            Family::LitterRobot3 => {
                let start = api::timestamp(&self.data["sleepModeTime"])?;
                let mins = i64::from(start.hour() * 60 + start.minute());
                for day in 0..7 {
                    days.push(SleepDay {
                        day,
                        sleep_time: time(mins),
                        wake_time: time(mins + 480),
                        enabled: flag(&self.data["sleepModeActive"]),
                        full_day: false,
                    });
                }
            }
            Family::LitterRobot4 | Family::LitterRobot5 => {
                for (i, name) in DAYS.iter().enumerate() {
                    let entry = if self.family == Family::LitterRobot4 {
                        self.data["weekdaySleepModeEnabled"].get(*name)
                    } else {
                        self.data["sleepSchedules"].as_array().and_then(|days| {
                            days.iter()
                                .find(|d| integer(&d["dayOfWeek"]) == Some(i as i64))
                        })
                    };
                    let Some(entry) = entry else { continue };
                    let (Some(s), Some(w)) =
                        (integer(&entry["sleepTime"]), integer(&entry["wakeTime"]))
                    else {
                        continue;
                    };
                    days.push(SleepDay {
                        day: i as u8,
                        sleep_time: time(s),
                        wake_time: time(w),
                        enabled: flag(&entry["isEnabled"]),
                        full_day: self.family == Family::LitterRobot4 && s == w,
                    });
                }
            }
        }
        Some(SleepSchedule { days })
    }
}
pub(super) fn minutes(args: &Value, key: &str) -> Result<Option<i64>> {
    match &args[key] {
        Value::Null => Ok(None),
        Value::String(s) => NaiveTime::parse_from_str(s, "%H:%M")
            .map(|t| Some(i64::from(t.hour() * 60 + t.minute())))
            .map_err(|_| Error::Invalid(format!("{key} must be HH:MM"))),
        v => v
            .as_i64()
            .filter(|n| (0..1440).contains(n) || (key == "wake_time" && *n == 1440))
            .map(Some)
            .ok_or_else(|| Error::Invalid(format!("{key} must be minutes since midnight"))),
    }
}

pub(super) fn schedule_update(robot: &Robot, args: &Value) -> Result<Value> {
    let enabled = bool_arg(args, "enabled")?;
    let day = if args["day_of_week"].is_null() {
        None
    } else {
        Some(int_arg(args, "day_of_week")?)
    };
    if day.is_some_and(|d| !(0..=6).contains(&d)) {
        return Err(Error::Invalid("day_of_week must be 0 through 6".into()));
    }
    let start = minutes(args, "start_time")?;
    let wake = minutes(args, "wake_time")?;
    let update = |entry: &mut Value, index: i64| -> Result<()> {
        if !entry.is_object() {
            return Err(unsupported_response("sleep schedule day"));
        }
        if day.is_none_or(|d| d == index) {
            entry["isEnabled"] = json!(enabled);
            if let Some(v) = start {
                entry["sleepTime"] = json!(v);
            }
            if let Some(v) = wake {
                entry["wakeTime"] = json!(v);
            }
        }
        Ok(())
    };
    let default_day = || json!({"isEnabled":false,"sleepTime":0,"wakeTime":0});
    if robot.family == Family::LitterRobot4 {
        let mut entries = robot.data["weekdaySleepModeEnabled"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (index, name) in DAYS.iter().enumerate() {
            let entry = entries.entry(*name).or_insert_with(default_day);
            if entry.is_null() {
                *entry = default_day();
            }
            update(entry, index as i64)?;
        }
        return Ok(Value::Object(entries));
    }
    let mut entries = robot.data["sleepSchedules"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if entries.is_empty() {
        entries = (0..7)
            .map(|i| json!({"dayOfWeek":i,"isEnabled":false,"sleepTime":0,"wakeTime":0}))
            .collect();
    }
    // LR5 accepts sparse schedules. Retain unmodified entries and their original order.
    for entry in &mut entries {
        let index =
            integer(&entry["dayOfWeek"]).ok_or_else(|| unsupported_response("dayOfWeek"))?;
        update(entry, index)?;
    }
    Ok(Value::Array(entries))
}
