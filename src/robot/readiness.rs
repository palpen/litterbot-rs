//! Readiness is a command precondition. The status display can explain a
//! conflict, but its text alone never authorizes an operation.
use super::*;

fn all_false(data: &Value, fields: &[&str]) -> bool {
    fields.iter().all(|key| boolean(&data[*key]) == Some(false))
}

fn motors_clear(data: &Value) -> bool {
    ["globeMotorFaultStatus", "globeMotorRetractFaultStatus"]
        .iter()
        .all(|key| {
            let v = &data[*key];
            v.as_str().is_some_and(|s| !s.trim().is_empty())
                && matches!(status::fault(v).as_str(), "NONE" | "FAULT_CLEAR")
        })
}

impl Robot {
    /// Return the most specific known contradiction to an otherwise ready display.
    pub(super) fn conflicting_status(&self) -> Option<&'static str> {
        let data = match self.family {
            Family::LitterRobot3 => return (!self.is_online()).then_some("OFFLINE"),
            Family::LitterRobot4 => &self.data,
            Family::LitterRobot5 => &self.data["state"],
            Family::FeederRobot => return None,
        };
        if flag(&data["isBonnetRemoved"]) {
            return Some("BR");
        }
        if flag(&data["isCatDetectPending"]) || flag(&data["extendedScaleActivity"]) {
            return Some("CD");
        }
        if data
            .get("pinchStatus")
            .is_some_and(|v| !matches!(v.as_str(), Some("Clear" | "CLEAR")))
        {
            return Some("PD");
        }
        if ["globeMotorFaultStatus", "globeMotorRetractFaultStatus"]
            .iter()
            .any(|key| {
                data.get(*key)
                    .is_some_and(|v| !matches!(status::fault(v).as_str(), "NONE" | "FAULT_CLEAR"))
            })
        {
            return Some("MOTOR_FAULT");
        }
        if self.family == Family::LitterRobot5 {
            for code in [
                status_maps::lr5_display_code_status(
                    data["displayCode"].as_str().unwrap_or_default(),
                ),
                status_maps::lr5_status_indicator(
                    data["statusIndicator"]["type"].as_str().unwrap_or_default(),
                ),
                status_maps::lr5_cycle_state_status(
                    data["robotCycleState"].as_str().unwrap_or_default(),
                ),
            ]
            .into_iter()
            .flatten()
            {
                if code != "RDY" {
                    return Some(code);
                }
            }
        }
        // Unknown or contradictory signals must not turn partial data into "Ready".
        self.unclear_sensors(data, false).then_some("UNKNOWN")
    }

    // For a preflight, require each expected field. A display can still show
    // an older device's incomplete status unless there is a contradiction.
    fn unclear_sensors(&self, data: &Value, require_all: bool) -> bool {
        let matches = |key: &str, expected: &str| match data.get(key) {
            Some(v) => v == expected,
            None => !require_all,
        };
        match self.family {
            Family::LitterRobot4 => {
                !matches("robotStatus", "ROBOT_IDLE")
                    || !matches("robotCycleStatus", "CYCLE_IDLE")
                    || !matches("robotCycleState", "CYCLE_STATE_WAIT_ON")
                    || !matches("displayCode", "DC_MODE_IDLE")
                    || !matches("catDetect", "CAT_DETECT_SCALE_CLEAR")
                    || !matches("pinchStatus", "CLEAR")
            }
            Family::LitterRobot5 => {
                !matches("powerStatus", "On")
                    || !matches("state", "StRobotIdle")
                    || !matches("cycleType", "StCycleIdle")
                    || !matches("cycleState", "StProcess")
                    || !matches("displayCode", "DcModeIdle")
                    || !matches("catDetect", "WeightClear")
                    || !matches("pinchStatus", "Clear")
                    || data.get("status").is_some_and(|s| {
                        !matches!(s.as_str(), Some("Ready" | "ROBOT_IDLE" | "Idle"))
                    })
                    || data.get("robotStatus").is_some_and(|s| s != "ROBOT_IDLE")
                    || data
                        .get("robotCycleState")
                        .is_some_and(|s| s != "CYCLE_STATE_WAIT_ON")
                    || data.get("statusIndicator").is_some_and(|s| {
                        !matches!(s["type"].as_str(), Some("READY" | "LITTER_LOW"))
                    })
                    || flag(&data["isDrawerRemoved"])
            }
            _ => false,
        }
    }

    /// Explain why the cached snapshot cannot be used for cleaning. A successful
    /// check here is informational. Dispatch always checks a new snapshot.
    pub fn cleaning_blocker(&self) -> Option<&'static str> {
        if self.family == Family::FeederRobot {
            return Some("device does not support cleaning");
        }
        if !self.is_online() || !self.is_on() || !self.is_onboarded() {
            return Some("device power, connectivity or registration unconfirmed");
        }
        if self.status_code() != Some("RDY") {
            return Some("device not ready or reports conflicting status");
        }
        let data = if self.family == Family::LitterRobot5 {
            &self.data["state"]
        } else {
            &self.data
        };
        let Some(last_seen) = api::timestamp(&data["lastSeen"]) else {
            return Some("missing device timestamp");
        };
        let age = Utc::now() - last_seen;
        if age > Duration::minutes(2) || age < -Duration::seconds(30) {
            return Some("device telemetry is stale or clock is out of sync");
        }
        let ready = match self.family {
            Family::LitterRobot3 => {
                boolean(&data["isDFITriggered"]) == Some(false) && data["unitStatus"] == "RDY"
            }
            Family::LitterRobot4 => {
                matches!(self.power_status(), "AC" | "DC")
                    && data["sleepStatus"] == "WAKE"
                    && all_false(
                        data,
                        &[
                            "isDFIFull",
                            "isCatDetectPending",
                            "isBonnetRemoved",
                            "isLaserDirty",
                            "isFirmwareUpdateTriggered",
                        ],
                    )
                    && motors_clear(data)
                    && !self.unclear_sensors(data, true)
            }
            Family::LitterRobot5 => {
                data["statusIndicator"]["type"] == "READY"
                    && all_false(
                        data,
                        &[
                            "isDrawerFull",
                            "isDrawerRemoved",
                            "isSleeping",
                            "isBonnetRemoved",
                            "isLaserDirty",
                            "isFirmwareUpdating",
                            "extendedScaleActivity",
                            "isGasSensorFaultDetected",
                        ],
                    )
                    && motors_clear(data)
                    && !self.unclear_sensors(data, true)
            }
            Family::FeederRobot => false,
        };
        (!ready).then_some("device sensors do not confirm readiness")
    }

    pub(super) async fn check_cleaning(&mut self, session: &Session) -> Result<()> {
        if self.family == Family::FeederRobot {
            return Err(self.unsupported("start_cleaning"));
        }
        // Never fill absent sensor readings from a previous successful poll.
        let current = Self::new(self.family, self.fetch_snapshot(session).await?)?;
        if current.id().trim().is_empty()
            || current.id() != self.id()
            || current.serial() != self.serial()
            || (self.family == Family::LitterRobot5
                && (!matches!(current.data["type"].as_str(), Some("LR5" | "LR5_PRO"))
                    || current.model() != self.model()))
        {
            return Err(Error::Protocol(
                "Cleaning snapshot does not match this device".into(),
            ));
        }
        let blocker = current.cleaning_blocker();
        self.update(current.data)?;
        if let Some(reason) = blocker {
            return Err(Error::Invalid(format!("Cleaning blocked: {reason}")));
        }
        Ok(())
    }
}
