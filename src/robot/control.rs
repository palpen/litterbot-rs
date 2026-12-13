//! Convenience methods for the library entry points documented by pylitterbot.
use super::*;
use chrono::{NaiveDate, NaiveTime};

/// A device activity with its UTC timestamp and decoded action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub timestamp: DateTime<Utc>,
    pub action: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DailyCycles {
    pub date: NaiveDate,
    pub cycles: u64,
}

/// Usage analytics as reported by a Litter-Robot 3 or 4.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Insight {
    pub total_cycles: u64,
    pub average_cycles: f64,
    pub cycle_history: Vec<DailyCycles>,
}

impl Robot {
    pub(super) async fn control(
        &mut self,
        session: &Session,
        op: &str,
        args: Value,
    ) -> Result<bool> {
        self.execute(session, op, &args)
            .await?
            .as_bool()
            .ok_or_else(|| unsupported_response(op))
    }
    pub async fn start_cleaning(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "start_cleaning", json!({})).await
    }
    pub async fn reset(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "reset_robot", json!({})).await
    }
    pub async fn reset_settings(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "reset_settings", json!({})).await
    }
    pub async fn reset_waste_drawer(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "reset_waste_drawer", json!({})).await
    }
    /// Submit one snack request. True means the cloud accepted the command.
    /// Check fresh feeding history before considering another request. A network
    /// error can leave the outcome unknown and is never retried automatically.
    pub async fn give_snack(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "give_snack", json!({})).await
    }
    pub async fn set_power_status(&mut self, session: &Session, enabled: bool) -> Result<bool> {
        self.control(session, "set_power_status", json!({"enabled":enabled}))
            .await
    }
    pub async fn set_night_light(&mut self, session: &Session, enabled: bool) -> Result<bool> {
        self.control(session, "set_night_light", json!({"enabled":enabled}))
            .await
    }
    pub async fn set_panel_lockout(&mut self, session: &Session, enabled: bool) -> Result<bool> {
        self.control(session, "set_panel_lockout", json!({"enabled":enabled}))
            .await
    }
    pub async fn set_wait_time(&mut self, session: &Session, minutes: u8) -> Result<bool> {
        self.control(session, "set_wait_time", json!({"minutes":minutes}))
            .await
    }
    pub async fn set_name(&mut self, session: &Session, name: &str) -> Result<bool> {
        self.control(session, "set_name", json!({"name":name}))
            .await
    }
    /// Update all scheduled days or just one. Sunday is 0. LR3 supports a daily eight-hour window.
    pub async fn set_sleep_mode(
        &mut self,
        session: &Session,
        enabled: bool,
        start: Option<NaiveTime>,
        wake: Option<NaiveTime>,
        day: Option<u8>,
    ) -> Result<bool> {
        let hhmm = |t: NaiveTime| t.format("%H:%M").to_string();
        self.control(session,"set_sleep_mode",json!({"enabled":enabled,"start_time":start.map(hhmm),"wake_time":wake.map(hhmm),"day_of_week":day})).await
    }
    pub async fn get_activity_history(
        &mut self,
        session: &Session,
        limit: usize,
    ) -> Result<Vec<Activity>> {
        let data = self
            .execute(session, "get_activity_history", &json!({"limit":limit}))
            .await?;
        let rows = data
            .as_array()
            .ok_or_else(|| unsupported_response("activities"))?;
        rows.iter()
            .map(|row| {
                Ok(Activity {
                    timestamp: api::timestamp(&row["timestamp"])
                        .ok_or_else(|| unsupported_response("activity timestamp"))?,
                    action: display(&row["action"]),
                })
            })
            .collect()
    }
    pub async fn get_insight(
        &mut self,
        session: &Session,
        days: u32,
        timezone_offset: Option<i32>,
    ) -> Result<Insight> {
        let data = self
            .execute(
                session,
                "get_insight",
                &json!({"days":days,"timezone_offset":timezone_offset}),
            )
            .await?;
        Ok(serde_json::from_value(data)?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NightLightMode {
    Off,
    On,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BrightnessLevel {
    Low = 25,
    Medium = 50,
    High = 100,
}

impl Robot {
    pub async fn change_filter(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "change_filter", json!({})).await
    }
    pub async fn toggle_hopper(&mut self, session: &Session, is_removed: bool) -> Result<bool> {
        self.control(session, "toggle_hopper", json!({"is_removed":is_removed}))
            .await
    }
    pub async fn set_night_light_mode(
        &mut self,
        session: &Session,
        mode: NightLightMode,
    ) -> Result<bool> {
        self.control(session, "set_night_light_mode", json!({"mode":mode}))
            .await
    }
    pub async fn set_night_light_brightness(
        &mut self,
        session: &Session,
        brightness: u8,
    ) -> Result<bool> {
        self.control(
            session,
            "set_night_light_brightness",
            json!({"brightness":brightness}),
        )
        .await
    }
    pub async fn set_night_light_settings(
        &mut self,
        session: &Session,
        mode: Option<NightLightMode>,
        brightness: Option<u8>,
        color: Option<[u8; 3]>,
    ) -> Result<bool> {
        self.control(
            session,
            "set_night_light_settings",
            json!({"mode":mode,"brightness":brightness,"color":color}),
        )
        .await
    }
    pub async fn set_panel_brightness(
        &mut self,
        session: &Session,
        brightness: BrightnessLevel,
    ) -> Result<bool> {
        self.control(
            session,
            "set_panel_brightness",
            json!({"brightness":brightness as u8}),
        )
        .await
    }
    pub async fn set_volume(&mut self, session: &Session, volume: u8) -> Result<bool> {
        self.control(session, "set_volume", json!({"volume":volume}))
            .await
    }
    pub async fn set_privacy_mode(&mut self, session: &Session, enabled: bool) -> Result<bool> {
        self.control(session, "set_privacy_mode", json!({"enabled":enabled}))
            .await
    }
    pub async fn get_firmware_details(
        &mut self,
        session: &Session,
        force_check: bool,
    ) -> Result<Value> {
        self.execute(
            session,
            "get_firmware_details",
            &json!({"force_check":force_check}),
        )
        .await
    }
    pub async fn get_latest_firmware(
        &mut self,
        session: &Session,
        force_check: bool,
    ) -> Result<Option<String>> {
        let latest = self
            .execute(
                session,
                "get_latest_firmware",
                &json!({"force_check":force_check}),
            )
            .await?;
        Ok(serde_json::from_value(latest)?)
    }
    pub async fn has_firmware_update(
        &mut self,
        session: &Session,
        force_check: bool,
    ) -> Result<bool> {
        self.control(
            session,
            "has_firmware_update",
            json!({"force_check":force_check}),
        )
        .await
    }
    pub async fn update_firmware(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "update_firmware", json!({})).await
    }
    /// Fetch LR5 activity records with the complete API payload, including pet visit details.
    pub async fn get_activities(
        &mut self,
        session: &Session,
        limit: Option<usize>,
        offset: Option<usize>,
        activity_type: Option<&str>,
    ) -> Result<Vec<Value>> {
        let data = self
            .execute(
                session,
                "get_activities",
                &json!({"limit":limit,"offset":offset,"activity_type":activity_type}),
            )
            .await?;
        Ok(serde_json::from_value(data)?)
    }
    pub async fn reassign_pet_visit(
        &mut self,
        session: &Session,
        event_id: &str,
        from_pet_id: Option<&str>,
        to_pet_id: Option<&str>,
    ) -> Result<Value> {
        self.execute(
            session,
            "reassign_pet_visit",
            &json!({"event_id":event_id,"from_pet_id":from_pet_id,"to_pet_id":to_pet_id}),
        )
        .await
    }
}
