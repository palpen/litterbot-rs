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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SleepDay {
    /// Sunday = 0.
    pub day: u8,
    pub sleep_time: NaiveTime,
    pub wake_time: NaiveTime,
    pub enabled: bool,
    pub full_day: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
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
            if now < end {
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

// LR3 also reports an enabled flag followed by an HH:MM:SS clock.
pub(super) fn lr3_enabled(value: &Value) -> Option<bool> {
    boolean(value).or_else(|| {
        let raw = value.as_str()?;
        let (prefix, clock) = raw.split_at_checked(1)?;
        NaiveTime::parse_from_str(clock, "%H:%M:%S").ok()?;
        match prefix {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }
    })
}

impl Robot {
    /// Provide a timezone for an LR3 whose snapshot lacks a valid IANA zone.
    /// Reads otherwise use UTC. Setting a local start time requires a zone.
    pub fn set_lr3_timezone(&mut self, timezone: Tz) {
        if self.family == Family::LitterRobot3 {
            self.data["timezone"] = json!(timezone.name());
        }
    }

    pub fn sleep_schedule(&self) -> Option<SleepSchedule> {
        let mut days = Vec::new();
        match self.family {
            Family::FeederRobot => return None,
            Family::LitterRobot3 => {
                let tz = self
                    .timezone()
                    .and_then(|name| name.parse().ok())
                    .unwrap_or(Tz::UTC);
                let start = api::timestamp(&self.data["sleepModeTime"])?.with_timezone(&tz);
                let mins = i64::from(start.hour() * 60 + start.minute());
                for day in 0..7 {
                    days.push(SleepDay {
                        day,
                        sleep_time: time(mins),
                        wake_time: time(mins + 480),
                        enabled: lr3_enabled(&self.data["sleepModeActive"])?,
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
                    let s = integer(&entry["sleepTime"]).filter(|v| (0..1440).contains(v))?;
                    let w = integer(&entry["wakeTime"]).filter(|v| (0..=1440).contains(v))?;
                    days.push(SleepDay {
                        day: i as u8,
                        sleep_time: time(s),
                        wake_time: time(w),
                        enabled: boolean(&entry["isEnabled"])?,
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
    // LR5 accepts sparse schedules. Retain unmodified entries and their original order.
    let mut seen = [false; 7];
    for entry in &mut entries {
        let index = integer(&entry["dayOfWeek"])
            .filter(|i| (0..=6).contains(i))
            .ok_or_else(|| unsupported_response("dayOfWeek"))?;
        if std::mem::replace(&mut seen[index as usize], true) {
            return Err(unsupported_response("duplicate sleep schedule day"));
        }
        update(entry, index)?;
    }
    for (i, present) in seen.into_iter().enumerate() {
        let index = i as i64;
        if !present && day.is_none_or(|d| d == index) {
            let mut entry = default_day();
            entry["dayOfWeek"] = json!(index);
            update(&mut entry, index)?;
            entries.push(entry);
        }
    }
    Ok(Value::Array(entries))
}

type Week = [Option<(bool, i64, i64)>; 7];

// Compare only settings, never transfer device-specific metadata or reorder
// the target's schedule. Keep the wire distinction between 0 and 1440.
fn week(family: Family, schedule: &Value) -> Result<Week> {
    let mut days = [None; 7];
    let invalid = || unsupported_response("sleep schedule");
    let mut add = |index: usize, day: &Value| -> Result<()> {
        let slot = days.get_mut(index).ok_or_else(invalid)?;
        if slot.is_some() {
            return Err(invalid());
        }
        *slot = Some((
            boolean(&day["isEnabled"]).ok_or_else(invalid)?,
            integer(&day["sleepTime"])
                .filter(|v| (0..1440).contains(v))
                .ok_or_else(invalid)?,
            integer(&day["wakeTime"])
                .filter(|v| (0..=1440).contains(v))
                .ok_or_else(invalid)?,
        ));
        Ok(())
    };
    match family {
        Family::LitterRobot4 => {
            for (i, key) in DAYS.iter().enumerate() {
                add(i, &schedule[*key])?;
            }
        }
        Family::LitterRobot5 => {
            for entry in schedule.as_array().ok_or_else(invalid)? {
                add(
                    entry["dayOfWeek"]
                        .as_u64()
                        .and_then(|n| n.try_into().ok())
                        .ok_or_else(invalid)?,
                    entry,
                )?;
            }
        }
        _ => return Err(invalid()),
    }
    Ok(days)
}

impl Robot {
    /// Copy a complete schedule between matching devices in one write. Local
    /// wall times are kept even if the devices have different timezones.
    /// Refresh source and target before presenting the change for approval.
    pub async fn copy_sleep_schedule(&mut self, session: &Session, source: &Robot) -> Result<bool> {
        if source.family != self.family
            || source.model() != self.model()
            || (source.family == Family::LitterRobot5
                && !matches!(source.data["type"].as_str(), Some("LR5" | "LR5_PRO")))
        {
            return Err(Error::Invalid("Sleep sync requires matching models".into()));
        }
        let key = match self.family {
            Family::LitterRobot3 => {
                if !source.timezone().is_some_and(|tz| tz.parse::<Tz>().is_ok()) {
                    return Err(Error::Invalid("Source LR3 timezone is unknown".into()));
                }
                let schedule = source
                    .sleep_schedule()
                    .ok_or_else(|| unsupported_response("source LR3 schedule"))?;
                let day = &schedule.days[0];
                return self
                    .set_sleep_mode(session, day.enabled, Some(day.sleep_time), None, None)
                    .await;
            }
            Family::LitterRobot4 => "weekdaySleepModeEnabled",
            Family::LitterRobot5 => "sleepSchedules",
            Family::FeederRobot => return Err(self.unsupported("copy_sleep_schedule")),
        };
        let plan = week(self.family, &source.data[key])?;
        let mut target = self.clone();
        for (index, day) in plan.into_iter().enumerate() {
            let (enabled, start, wake) = day.ok_or_else(|| {
                Error::Invalid("Cannot copy a source schedule with missing weekdays".into())
            })?;
            target.data[key] = schedule_update(
                &target,
                &json!({
                    "day_of_week":index,"enabled":enabled,"start_time":start,"wake_time":wake
                }),
            )?;
        }
        self.write_sleep_schedule(session, target.data[key].take())
            .await?;
        Ok(true)
    }

    pub(super) async fn write_sleep_schedule(
        &mut self,
        session: &Session,
        schedule: Value,
    ) -> Result<()> {
        let expected = week(self.family, &schedule)?;
        let key = match self.family {
            Family::LitterRobot4 => {
                let days = DAYS.iter().map(|name| {
                    let day = &schedule[*name];
                    json!({"sleepMinutes":day["sleepTime"],"wakeMinutes":day["wakeTime"],"enabled":day["isEnabled"]})
                }).collect::<Vec<_>>();
                self.lr4_command(session, "setSleepWakeTimes", Some(json!({"days":days})))
                    .await?;
                "weekdaySleepModeEnabled"
            }
            Family::LitterRobot5 => {
                let path = api::url(api::LR5, &["robots", self.serial()])?;
                session
                    .request(
                        "PATCH",
                        path.as_str(),
                        Some(&json!({"sleepSchedules":schedule})),
                        &[],
                    )
                    .await?;
                "sleepSchedules"
            }
            _ => return Err(self.unsupported("write_sleep_schedule")),
        };
        // A command acknowledgement isn't the schedule. Do not fill missing
        // days from the old snapshot or optimistically mark it confirmed.
        let snapshot = self.fetch_snapshot(session).await?;
        let confirmed = week(self.family, &snapshot[key])?;
        self.update(snapshot)?;
        if confirmed != expected {
            return Err(Error::Protocol(
                "Sleep schedule requested but not confirmed".into(),
            ));
        }
        Ok(())
    }
}
