//! Whisker device families, normalized telemetry and model-specific operations.
mod api;
mod feeder;
mod lr3;
mod lr4;
mod lr5;
mod queries;
mod readiness;
mod schedule;
mod status;

pub use api::{discover, feeder_model};
pub use queries::LR4_MODEL;
pub use schedule::{SleepDay, SleepSchedule};

use crate::{Error, Result, Session};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Family {
    LitterRobot3,
    LitterRobot4,
    LitterRobot5,
    FeederRobot,
}

#[derive(Debug, Clone)]
pub struct Robot {
    pub family: Family,
    /// The device snapshot as received from Whisker, including unfamiliar fields.
    pub data: Value,
    minimum_cycles_left: i64,
    litter_measurement: i64,
    measurement_expires: Option<DateTime<Utc>>,
    firmware_cache: Option<(DateTime<Utc>, Value)>,
}

impl Robot {
    pub fn new(family: Family, data: Value) -> Result<Self> {
        let mut robot = Self {
            family,
            data: json!({}),
            minimum_cycles_left: 3,
            litter_measurement: 500,
            measurement_expires: None,
            firmware_cache: None,
        };
        robot.update(data)?;
        if robot.serial().trim().is_empty() {
            return Err(Error::Invalid(
                "Robot data is missing its serial number".into(),
            ));
        }
        Ok(robot)
    }

    pub fn serial(&self) -> &str {
        let key = if self.family == Family::LitterRobot3 {
            "litterRobotSerial"
        } else {
            "serial"
        };
        self.data[key].as_str().unwrap_or_default()
    }
    fn id_key(&self) -> &'static str {
        match self.family {
            Family::LitterRobot3 => "litterRobotId",
            Family::LitterRobot4 => "unitId",
            Family::LitterRobot5 => "serial",
            Family::FeederRobot => "id",
        }
    }
    pub fn id(&self) -> String {
        match &self.data[self.id_key()] {
            Value::String(id) => id.clone(),
            Value::Number(id) if id.is_u64() => id.to_string(),
            _ => String::new(),
        }
    }
    pub fn name(&self) -> &str {
        let key = if self.family == Family::LitterRobot3 {
            "litterRobotNickname"
        } else {
            "name"
        };
        self.data[key].as_str().unwrap_or_default()
    }
    pub fn model(&self) -> &str {
        match self.family {
            Family::LitterRobot3 => "Litter-Robot 3",
            Family::LitterRobot4 => "Litter-Robot 4",
            Family::LitterRobot5 => match self.data["type"].as_str() {
                Some("LR5_PRO") => "Litter-Robot 5 Pro",
                Some("LR5") => "Litter-Robot 5",
                Some(v) => v,
                None => "Unknown",
            },
            Family::FeederRobot => "Feeder-Robot",
        }
    }
    pub fn timezone(&self) -> Option<&str> {
        let key = if self.family == Family::LitterRobot4 {
            "unitTimezone"
        } else {
            "timezone"
        };
        self.data[key].as_str()
    }

    /// Apply a device update. WebSocket updates may omit unchanged top-level fields.
    pub fn update(&mut self, patch: Value) -> Result<()> {
        let Value::Object(fields) = patch else {
            return Err(Error::Protocol("Expected a robot object".into()));
        };
        let serial_key = if self.family == Family::LitterRobot3 {
            "litterRobotSerial"
        } else {
            "serial"
        };
        let id_key = self.id_key();
        let foreign_id = self.data.get(id_key).is_some_and(|id| {
            fields
                .get(id_key)
                .is_some_and(|updated| display(updated) != display(id))
        });
        let foreign_state = self.family == Family::LitterRobot5
            && fields
                .get("state")
                .and_then(|s| s.get("serial"))
                .is_some_and(|serial| {
                    serial != fields.get(serial_key).unwrap_or(&self.data[serial_key])
                });
        if foreign_id
            || foreign_state
            || (!self.serial().is_empty()
                && fields.get(serial_key).is_some_and(|v| v != self.serial()))
        {
            return Err(Error::Protocol(
                "Update belongs to a different robot".into(),
            ));
        }
        let mut fields = fields;
        let target = self
            .data
            .as_object_mut()
            .ok_or_else(|| Error::Invalid("Expected a robot object".into()))?;
        if self.family == Family::LitterRobot5 {
            // These fields are populated only by the dedicated camera API.
            for key in [
                "cameraAudioEnabled",
                "cameraAudioVerifiedAt",
                "cameraAudioPending",
            ] {
                fields.remove(key);
            }
            if fields.get("cameraMetadata").is_some_and(|metadata| {
                target
                    .get("cameraMetadata")
                    .is_some_and(|old| old["deviceId"] != metadata["deviceId"])
            }) {
                // A replacement camera must not inherit the previous device's state.
                target.remove("cameraAudioPending");
                target.remove("cameraAudioVerifiedAt");
                target.insert("cameraAudioEnabled".into(), Value::Null);
            } else if fields.contains_key("soundSettings")
                && target.contains_key("cameraAudioEnabled")
            {
                // A later summary is not confirmation of the requested mute state.
                // Keep the time of the last dedicated readback for diagnostics.
                target.insert("cameraAudioEnabled".into(), Value::Null);
            }
        }
        target.extend(fields);
        match self.family {
            Family::LitterRobot3 => {
                let remaining = match self.data["unitStatus"].as_str() {
                    Some("RDY") => 3,
                    Some("DF1") => self.minimum_cycles_left.min(2),
                    Some("DF2") => self.minimum_cycles_left.min(1),
                    Some("SDF" | "DFS") => 0,
                    _ => self.minimum_cycles_left,
                };
                self.minimum_cycles_left = remaining;
            }
            Family::LitterRobot4 | Family::LitterRobot5 => {
                let (cleaning, level) = self.litter_sensor();
                let now = Utc::now();
                if cleaning {
                    self.measurement_expires = Some(now + Duration::minutes(1));
                } else if self.measurement_expires.is_none_or(|d| d <= now)
                    || self.litter_measurement.abs_diff(level) < 10
                {
                    self.litter_measurement = level;
                }
            }
            Family::FeederRobot => {}
        }
        Ok(())
    }

    fn litter_sensor(&self) -> (bool, i64) {
        let (cleaning, level) = if self.family == Family::LitterRobot4 {
            (
                self.data["robotStatus"] == "ROBOT_CLEAN",
                self.data.get("litterLevel"),
            )
        } else {
            let state = &self.data["state"];
            (
                state
                    .get("cycleType")
                    .or_else(|| state.get("robotCycleState"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_uppercase()
                    .contains("CLEAN"),
                state
                    .get("globeLitterLevel")
                    .or_else(|| state.get("litterLevel")),
            )
        };
        (cleaning, level.and_then(integer).unwrap_or(500))
    }

    /// Execute an operation using the argument names documented by the MCP tools.
    /// Successful settings return a boolean. Reads return structured JSON.
    pub async fn execute(
        &mut self,
        session: &Session,
        operation: &str,
        args: &Value,
    ) -> Result<Value> {
        match operation {
            "start_cleaning" => self.check_cleaning(session).await?,
            "get_robot_status" => return Ok(self.status()),
            "refresh" => {
                self.refresh(session).await?;
                return Ok(self.status());
            }
            _ => {}
        }
        match self.family {
            Family::LitterRobot3 => self.lr3_execute(session, operation, args).await,
            Family::LitterRobot4 => self.lr4_execute(session, operation, args).await,
            Family::LitterRobot5 => self.lr5_execute(session, operation, args).await,
            Family::FeederRobot => self.feeder_execute(session, operation, args).await,
        }
    }
    fn unsupported(&self, op: &str) -> Error {
        Error::Unsupported(format!("{op} is unavailable on {}", self.model()))
    }
}

fn integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}
fn number(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .unwrap_or_default()
}
fn flag(v: &Value) -> bool {
    boolean(v) == Some(true)
}
fn boolean(v: &Value) -> Option<bool> {
    match v {
        Value::String(s) if s == "1" || s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s == "0" || s.eq_ignore_ascii_case("false") => Some(false),
        Value::Number(n) if n.as_i64() == Some(1) => Some(true),
        Value::Number(n) if n.as_i64() == Some(0) => Some(false),
        _ => v.as_bool(),
    }
}
fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}
fn int_arg(args: &Value, key: &str) -> Result<i64> {
    args[key]
        .as_i64()
        .ok_or_else(|| Error::Invalid(format!("{key} must be an integer")))
}
fn bool_arg(args: &Value, key: &str) -> Result<bool> {
    args[key]
        .as_bool()
        .ok_or_else(|| Error::Invalid(format!("{key} must be boolean")))
}
fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| Error::Invalid(format!("{key} must be a string")))
}
fn positive_arg(args: &Value, key: &str, default: i64) -> Result<i64> {
    let n = if args.get(key).is_some() {
        int_arg(args, key)?
    } else {
        default
    };
    if n < 1 {
        Err(Error::Invalid(format!("{key} must be positive")))
    } else {
        Ok(n)
    }
}
fn wait_time(args: &Value, times: &[i64]) -> Result<i64> {
    let n = int_arg(args, "minutes")?;
    if !times.contains(&n) {
        return Err(Error::Invalid(format!("minutes must be one of {times:?}")));
    }
    Ok(n)
}
fn brightness(args: &Value) -> Result<&'static str> {
    match int_arg(args, "brightness")? {
        25 => Ok("Low"),
        50 => Ok("Medium"),
        100 => Ok("High"),
        _ => Err(Error::Invalid("brightness must be 25, 50, or 100".into())),
    }
}
fn light_mode(args: &Value) -> Result<&'static str> {
    match str_arg(args, "mode")?.to_ascii_lowercase().as_str() {
        "on" => Ok("On"),
        "off" => Ok("Off"),
        "auto" => Ok("Auto"),
        _ => Err(Error::Invalid("mode must be on, off, or auto".into())),
    }
}
fn unsupported_response(name: &str) -> Error {
    Error::Protocol(format!("Malformed {name} response"))
}
mod control;
mod status_maps;
pub use control::{Activity, BrightnessLevel, DailyCycles, Insight, NightLightMode};
#[cfg(test)]
mod tests;
