use super::{
    api::{self, FEEDER},
    queries::{FEEDER_SET_MEAL_INSERT_SIZE, FEEDER_SET_NAME},
    status::extend,
    *,
};
use chrono::{Datelike, NaiveDate, NaiveTime, TimeZone};
use chrono_tz::Tz;
use uuid::Uuid;

const COMMAND: &str = "https://42nk7qrhdg.execute-api.us-east-1.amazonaws.com/prod/command/feeder";
const SCHEDULE: &str =
    "https://42nk7qrhdg.execute-api.us-east-1.amazonaws.com/prod/feeder/schedule";
const COMMAND_KEY: &str = "w2tPFbjlP13GUmb8dMjUL5B2YyPVD3pJ7Ey6fz8v";
const NO_SKIP: &str = "0000-01-01T00:00:00.000";
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn next_occurrence(
    meal: &Value,
    now: DateTime<Tz>,
    skip: Option<NaiveDate>,
) -> Option<DateTime<Tz>> {
    let hour = u32::try_from(integer(&meal["hour"])?).ok()?;
    let minute = u32::try_from(integer(&meal["minute"])?).ok()?;
    let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
    let today = now.weekday().num_days_from_monday() as usize;
    meal["days"]
        .as_array()?
        .iter()
        .filter_map(|name| {
            let day = WEEKDAYS.iter().position(|d| Some(*d) == name.as_str())?;
            let mut ahead = (day + 7 - today) % 7;
            if ahead == 0 && time <= now.time() {
                ahead = 7;
            }
            let mut date = now.date_naive() + Duration::days(ahead as i64);
            if skip == Some(date) {
                date += Duration::days(7);
            }
            let local = date.and_time(time);
            let zone = now.timezone();
            if let Some(t) = zone.from_local_datetime(&local).earliest() {
                return Some(t);
            }
            // A meal during the spring DST gap uses the offset in effect before the jump.
            let earlier = zone
                .from_local_datetime(&(local - Duration::hours(1)))
                .earliest()?;
            Some(earlier + Duration::hours(1))
        })
        .min()
}

fn skip_date(meal: &Value) -> Option<NaiveDate> {
    let skip = meal["skip"].as_str()?;
    if skip == NO_SKIP {
        return None;
    }
    skip.split('T').next()?.parse().ok()
}

fn last_portion(record: Option<&Value>, snack: bool) -> Option<(DateTime<Utc>, Value)> {
    let record = record?;
    let at = api::timestamp(&record["timestamp"])?;
    let amount = number(&record["amount"])
        * if snack {
            1.0
        } else {
            number(&record["meal_total_portions"])
        };
    let name = if snack {
        "snack"
    } else {
        record["meal_name"].as_str().unwrap_or_default()
    };
    Some((
        at,
        json!({"timestamp":api::datetime_str(at),"amount":amount,"name":name}),
    ))
}

impl Robot {
    pub fn active_schedule(&self) -> Option<&Value> {
        self.data["state"]
            .get("active_schedule")
            .filter(|schedule| schedule.is_object())
    }
    /// Sum only the records in the existing snapshot. Discovery normally
    /// contains at most one day. For a complete window, use
    /// [Self::fetch_food_dispensed_since] instead.
    pub fn get_food_dispensed_since(&self, start: DateTime<Utc>) -> f64 {
        ["feeding_meal", "feeding_snack"]
            .iter()
            .filter_map(|key| self.data[*key].as_array())
            .flatten()
            .filter(|row| api::timestamp(&row["timestamp"]).is_some_and(|at| at >= start))
            .map(|row| number(&row["amount"]) * row.get("meal_total_portions").map_or(1.0, number))
            .sum()
    }
    /// Request dispensed meals and snacks directly for up to seven days.
    pub async fn fetch_food_dispensed_since(
        &self,
        session: &Session,
        start: DateTime<Utc>,
    ) -> Result<f64> {
        self.fetch_food_interval(session, start, Utc::now()).await
    }

    async fn fetch_food_interval(
        &self,
        session: &Session,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<f64> {
        if self.family != Family::FeederRobot {
            return Err(self.unsupported("get_food_dispensed"));
        }
        if start >= end || end - start > Duration::days(7) {
            return Err(Error::Invalid(
                "Feeding history must cover a positive interval of at most seven days".into(),
            ));
        }
        let id = integer(&self.data["id"]).ok_or_else(|| unsupported_response("feeder id"))?;
        let filter = format!(
            r#"(where: {{status: {{_eq: dispensed}}, timestamp: {{_gte: "{}", _lte: "{}"}}}})"#,
            start.to_rfc3339(),
            end.to_rfc3339()
        );
        let query = format!(
            "query FeederHistory($id: Int!) {{ feeder_unit_by_pk(id: $id) {{
                serial
                feeding_meal{filter} {{ timestamp amount meal_total_portions }}
                feeding_snack{filter} {{ timestamp amount }}
            }} }}"
        );
        let data = api::graphql(
            session,
            FEEDER,
            &query,
            json!({"id":id}),
            "feeder_unit_by_pk",
        )
        .await?;
        if data["serial"] != self.serial() {
            return Err(unsupported_response("feeder history identity"));
        }
        let invalid = || unsupported_response("feeding history");
        let mut total = 0.0;
        for key in ["feeding_meal", "feeding_snack"] {
            for row in data[key].as_array().ok_or_else(invalid)? {
                let at = api::timestamp(&row["timestamp"]).ok_or_else(invalid)?;
                if !(start..=end).contains(&at) {
                    continue;
                }
                let amount = row["amount"]
                    .as_f64()
                    .or_else(|| row["amount"].as_str()?.parse().ok())
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .ok_or_else(invalid)?;
                let portions = if key == "feeding_meal" {
                    integer(&row["meal_total_portions"])
                        .filter(|n| *n > 0)
                        .ok_or_else(invalid)?
                } else {
                    1
                };
                total += amount * portions as f64;
                if !total.is_finite() {
                    return Err(invalid());
                }
            }
        }
        Ok(total)
    }

    fn feeder_zone(&self) -> Option<Tz> {
        self.timezone()?.parse().ok()
    }
    pub fn next_feeding_at(&self, now: DateTime<Utc>) -> Option<DateTime<Tz>> {
        if flag(&self.data["state"]["info"]["gravity"]) {
            return None;
        }
        let local = now.with_timezone(&self.feeder_zone()?);
        self.active_schedule()?["meals"]
            .as_array()?
            .iter()
            .filter(|meal| boolean(&meal["paused"]) == Some(false))
            .filter_map(|meal| next_occurrence(meal, local, skip_date(meal)))
            .min()
    }

    /// Next eligible meal in this feeder's configured timezone.
    pub fn next_feeding(&self) -> Option<DateTime<Tz>> {
        self.next_feeding_at(Utc::now())
    }

    pub fn meal_insert_size(&self) -> f64 {
        match self.data["state"]["info"].get("mealInsertSize") {
            None => 0.25,
            Some(value) => match integer(value) {
                Some(0) => 0.25,
                Some(1) => 0.125,
                _ => 0.0,
            },
        }
    }

    pub async fn set_gravity_mode(&mut self, session: &Session, enabled: bool) -> Result<bool> {
        self.control(session, "set_gravity_mode", json!({"enabled":enabled}))
            .await
    }

    pub async fn set_meal_insert_size(&mut self, session: &Session, cups: f64) -> Result<bool> {
        self.control(
            session,
            "set_meal_insert_size",
            json!({"meal_insert_size":cups}),
        )
        .await
    }

    /// Replace the meals of the active schedule. Use the existing meal objects from active_schedule.
    pub async fn set_schedule(&mut self, session: &Session, meals: &[Value]) -> Result<bool> {
        self.control(session, "set_schedule", json!({"meals":meals}))
            .await
    }

    pub async fn clear_schedule(&mut self, session: &Session) -> Result<bool> {
        self.control(session, "clear_schedule", json!({})).await
    }

    pub async fn skip_meal(
        &mut self,
        session: &Session,
        meal_number: i64,
        skip: bool,
    ) -> Result<bool> {
        self.control(
            session,
            "skip_meal",
            json!({"meal_number":meal_number,"skip":skip}),
        )
        .await
    }

    pub async fn pause_meal(
        &mut self,
        session: &Session,
        meal_number: i64,
        paused: bool,
    ) -> Result<bool> {
        self.control(
            session,
            "pause_meal",
            json!({"meal_number":meal_number,"paused":paused}),
        )
        .await
    }

    pub(super) fn feeder_status(&self, result: &mut Value) {
        let info = &self.data["state"]["info"];
        let levels = [0, 5, 10, 20, 30, 40, 50, 60, 70, 100];
        let food_level = integer(&info["level"])
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|i| levels.get(i))
            .copied();
        let meal = last_portion(self.data["feeding_meal"].get(0), false);
        let snack = last_portion(self.data["feeding_snack"].get(0), true);
        let last = match (&meal, &snack) {
            (Some((ma, m)), Some((sa, _))) if ma > sa => Some(m),
            (_, Some((_, s))) => Some(s),
            (Some((_, m)), None) => Some(m),
            _ => None,
        };
        extend(
            result,
            json!({
                "food_level": food_level,
                "motor_jammed": boolean(&info["motorJammed"]),
                "chute_full": boolean(&info["chuteFull"]),
                "gravity_mode_enabled": flag(&info["gravity"]),
                "is_onboarded": self.is_onboarded(),
                "last_feeding": last,
                "last_meal": meal.map(|(_, value)| value),
                "last_snack": snack.map(|(_, value)| value),
                "meal_insert_size": self.meal_insert_size(),
                "night_light_mode_enabled": flag(&info["autoNightMode"]),
                "panel_lock_enabled": flag(&info["panelLockout"]),
                "updated_at": self.data["state"]["updated_at"],
                "active_schedule": self.active_schedule(),
                "next_feeding": self.next_feeding().map(|time| time.to_rfc3339()),
                "setup_date": self.data["created_at"]
            }),
        );
    }

    async fn feeder_command(&self, session: &Session, command: &str, value: bool) -> Result<()> {
        let body = json!({"command":command,"id":Uuid::new_v4().to_string(),"serial":self.serial(),"value":u8::from(value)});
        session
            .request("POST", COMMAND, Some(&body), &[("x-api-key", COMMAND_KEY)])
            .await?;
        Ok(())
    }
    async fn set_feeder_schedule(&mut self, session: &Session, meals: &[Value]) -> Result<()> {
        let schedule = self.active_schedule().ok_or_else(|| {
            Error::Invalid("Feeder-Robot has no active feeding schedule to update.".into())
        })?;
        let body = json!({"setActive":true,"schedule":{"id":schedule["id"],"name":schedule["name"],"serial":self.serial(),"createdAt":schedule["created_at"],"meals":meals}});
        session
            .request("POST", SCHEDULE, Some(&body), &[("x-api-key", COMMAND_KEY)])
            .await?;
        self.data["state"]["active_schedule"]["meals"] = json!(meals);
        self.data["state"]["updated_at"] = json!(api::datetime_str(Utc::now()));
        Ok(())
    }

    pub(super) async fn feeder_execute(
        &mut self,
        session: &Session,
        op: &str,
        args: &Value,
    ) -> Result<Value> {
        match op {
            "get_food_dispensed" => {
                let hours = positive_arg(args, "hours", 24)?;
                if hours > 168 {
                    return Err(Error::Invalid("hours must be between 1 and 168".into()));
                }
                let end = Utc::now();
                let start = end - Duration::hours(hours);
                let cups = self.fetch_food_interval(session, start, end).await?;
                Ok(
                    json!({"robot":self.name(),"cups_dispensed":cups,"hours":hours,
                        "coverage_start":start,"coverage_end":end}),
                )
            }
            "get_food_dispensed_since" => {
                let start = api::timestamp(&args["start"])
                    .ok_or_else(|| Error::Invalid("Expected an ISO timestamp in start".into()))?;
                Ok(json!(
                    self.fetch_food_dispensed_since(session, start).await?
                ))
            }
            "give_snack" => {
                self.feeder_command(session, "giveSnack", true).await?;
                Ok(json!(true))
            }
            "set_gravity_mode" | "set_panel_lockout" | "set_night_light" => {
                let enabled = bool_arg(args, "enabled")?;
                let (command, field) = match op {
                    "set_gravity_mode" => ("setGravityMode", "gravity"),
                    "set_panel_lockout" => ("setPanelLockout", "panelLockout"),
                    _ => ("setAutoNightMode", "autoNightMode"),
                };
                self.feeder_command(session, command, enabled).await?;
                self.data["state"]["info"][field] = json!(enabled);
                if op == "set_gravity_mode" {
                    self.data["state"]["updated_at"] = json!(api::datetime_str(Utc::now()));
                }
                Ok(json!(true))
            }
            "set_name" => {
                let name = str_arg(args, "name")?;
                let id = integer(&self.data["id"])
                    .ok_or_else(|| Error::Invalid("Missing feeder id".into()))?;
                let data = api::graphql(
                    session,
                    FEEDER,
                    FEEDER_SET_NAME,
                    json!({"id":id,"name":name}),
                    "update_feeder_unit_by_pk",
                )
                .await?;
                self.update(data)?;
                Ok(json!(self.name() == name))
            }
            "set_meal_insert_size" => {
                let cups = args["meal_insert_size"]
                    .as_f64()
                    .ok_or_else(|| Error::Invalid("Expected meal_insert_size in cups".into()))?;
                let insert = match cups {
                    0.25 => 0,
                    0.125 => 1,
                    _ => {
                        return Err(Error::Invalid(
                            "Only 0.25 and 0.125 cup inserts are supported".into(),
                        ));
                    }
                };
                let state_id = integer(&self.data["state"]["id"])
                    .ok_or_else(|| Error::Invalid("Missing feeder state ID".into()))?;
                let variables = json!({"id":state_id,"state":{"mealInsertSize":insert,"historyInvalidationDate":Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()}});
                let data = api::graphql(
                    session,
                    FEEDER,
                    FEEDER_SET_MEAL_INSERT_SIZE,
                    variables,
                    "update_feeder_unit_state_by_pk",
                )
                .await?;
                extend(&mut self.data["state"], data);
                Ok(json!(self.meal_insert_size() == cups))
            }
            "set_schedule" => {
                let meals = args["meals"]
                    .as_array()
                    .ok_or_else(|| Error::Invalid("Expected an array of meals".into()))?;
                self.set_feeder_schedule(session, meals).await?;
                Ok(json!(true))
            }
            "clear_schedule" => {
                session
                    .request(
                        "POST",
                        &format!("{SCHEDULE}/clear"),
                        Some(&json!({"serial":self.serial()})),
                        &[("x-api-key", COMMAND_KEY)],
                    )
                    .await?;
                if self.active_schedule().is_some() {
                    self.data["state"]["active_schedule"]["meals"] = json!([]);
                }
                self.data["state"]["updated_at"] = json!(api::datetime_str(Utc::now()));
                Ok(json!(true))
            }
            "pause_meal" | "skip_meal" => {
                let key = if op == "skip_meal" { "skip" } else { "paused" };
                let enabled = match args.get(key) {
                    Some(_) => bool_arg(args, key)?,
                    None => true,
                };
                let number = int_arg(args, "meal_number")?;
                let mut meals = self
                    .active_schedule()
                    .and_then(|s| s["meals"].as_array())
                    .cloned()
                    .ok_or_else(|| {
                        Error::Invalid(
                            "Feeder-Robot has no active feeding schedule to update.".into(),
                        )
                    })?;
                let meal = meals
                    .iter_mut()
                    .find(|m| integer(&m["mealNumber"]) == Some(number))
                    .ok_or_else(|| {
                        Error::Invalid(format!(
                            "No meal with mealNumber {number} in the active schedule."
                        ))
                    })?;
                meal[key] = if op == "pause_meal" {
                    json!(enabled)
                } else if enabled {
                    let zone = self
                        .feeder_zone()
                        .ok_or_else(|| Error::Invalid("Invalid feeder timezone".into()))?;
                    json!(
                        next_occurrence(meal, Utc::now().with_timezone(&zone), None)
                            .map(|t| t.format("%Y-%m-%dT00:00:00.000").to_string())
                            .ok_or_else(|| Error::Invalid(
                                "Meal has no scheduled occurrence".into()
                            ))?
                    )
                } else {
                    json!(NO_SKIP)
                };
                self.set_feeder_schedule(session, &meals).await?;
                Ok(json!(true))
            }
            _ => Err(self.unsupported(op)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_tests::{exchange, mock, tokens};

    fn feeder() -> Robot {
        Robot::new(
            Family::FeederRobot,
            serde_json::from_str(include_str!("../../tests/fixtures/robots/feeder.json")).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn one_skipped_occurrence_does_not_hide_the_recurrence() {
        let mut robot = feeder();
        let lunch = robot.data["state"]["active_schedule"]["meals"][1].clone();
        robot.data["state"]["active_schedule"]["meals"] = json!([lunch]);
        let now = "2022-07-21T16:00:00Z".parse().unwrap();
        assert_eq!(
            robot.next_feeding_at(now).unwrap().to_rfc3339(),
            "2022-07-22T12:00:00-06:00"
        );
        // A skip tomorrow must not cancel today's meal.
        robot.data["state"]["active_schedule"]["meals"][0]["skip"] =
            json!("2022-07-22T00:00:00.000");
        assert_eq!(
            robot.next_feeding_at(now).unwrap().to_rfc3339(),
            "2022-07-21T12:00:00-06:00"
        );
    }

    #[tokio::test]
    async fn history_fetches_requested_window_and_rejects_incomplete_data() {
        let (listener, session) = mock(Some(tokens(3600))).await;
        let mut robot = feeder();
        // Replace the fixture's cached rows to catch accidental cache reads.
        robot.data["feeding_meal"] = json!([]);
        robot.data["feeding_snack"] = json!([]);
        let server = tokio::spawn(async move {
            exchange(&listener, |r| {
                assert_eq!(r.json["variables"]["id"], 1);
                let query = r.json["query"].as_str().unwrap();
                assert_eq!(
                    query.matches("_gte: \"2022-09-01T19:00:00+00:00\"").count(),
                    2
                );
                assert_eq!(
                    query.matches("_lte: \"2022-09-08T19:00:00+00:00\"").count(),
                    2
                );
                (200, json!({"data":{"feeder_unit_by_pk":feeder().data}}))
            })
            .await;
            exchange(&listener, |_| {
                (200, json!({"data":{"feeder_unit_by_pk":{"serial":"RF1C000001", "feeding_meal":[]}}}))
            }).await;
            exchange(&listener, |_| {
                (200, json!({"data":{"feeder_unit_by_pk":{"serial":"RF1C000001", "feeding_meal":[], "feeding_snack":[{"timestamp": Utc::now()-Duration::days(3), "amount":0.125}]}}}))
            }).await;
        });
        let end = "2022-09-08T19:00:00Z".parse::<DateTime<Utc>>().unwrap();
        assert_eq!(
            robot
                .fetch_food_interval(&session, end - Duration::days(7), end)
                .await
                .unwrap(),
            0.5
        );
        assert!(
            robot
                .execute(&session, "get_food_dispensed", &json!({"hours":169}))
                .await
                .is_err()
        );
        assert!(
            robot
                .execute(&session, "get_food_dispensed", &json!({}))
                .await
                .is_err()
        );
        let result = robot
            .execute(&session, "get_food_dispensed", &json!({"hours":168}))
            .await
            .unwrap();
        assert_eq!(result["cups_dispensed"], 0.125);
        assert_eq!(
            api::timestamp(&result["coverage_end"]).unwrap()
                - api::timestamp(&result["coverage_start"]).unwrap(),
            Duration::days(7)
        );
        server.await.unwrap();
    }

    #[test]
    fn calculates_portions_and_next_active_meal_in_robot_timezone() {
        let mut robot = feeder();
        let state = robot.status();
        assert_eq!(state["food_level"], 10);
        assert_eq!(state["meal_insert_size"], 0.125);
        assert_eq!(state["last_feeding"]["name"], "Lunch");
        assert_eq!(state["last_feeding"]["amount"], 0.25);
        let when = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        assert_eq!(
            robot.get_food_dispensed_since(when("2022-08-01T00:00:00Z")),
            0.75
        );
        assert_eq!(
            robot.get_food_dispensed_since(when("2022-09-01T00:00:00Z")),
            0.5
        );
        for (utc, local) in [
            ("2022-07-21T06:00:00Z", "2022-07-21T06:30:00-06:00"),
            ("2022-07-21T13:00:00Z", "2022-07-22T06:30:00-06:00"),
            ("2022-07-22T13:00:00Z", "2022-07-22T12:00:00-06:00"),
        ] {
            assert_eq!(
                robot.next_feeding_at(when(utc)).unwrap().to_rfc3339(),
                local
            );
        }
        robot.data["state"]["info"]["gravity"] = json!(true);
        assert!(robot.next_feeding().is_none());
    }

    #[tokio::test]
    async fn validates_feeder_commands_and_commits_schedule_only_after_success() {
        let (listener, session) = mock(Some(tokens(3600))).await;
        let server = tokio::spawn(async move {
            exchange(&listener, |r| {
                assert_eq!(r.method, "POST");
                assert_eq!(r.path, "/prod/command/feeder");
                assert_eq!(r.headers["x-api-key"], COMMAND_KEY);
                assert_eq!(r.json["command"], "giveSnack");
                assert_eq!(r.json["value"], 1);
                assert_eq!(r.json["serial"], "RF1C000001");
                assert!(Uuid::parse_str(r.json["id"].as_str().unwrap()).is_ok());
                (200, Value::Null)
            })
            .await;
            for (paused, status) in [(true, 200), (false, 503)] {
                exchange(&listener, |r| {
                    assert_eq!(r.path, "/prod/feeder/schedule");
                    assert_eq!(r.json["setActive"], true);
                    assert_eq!(
                        r.json["schedule"]["createdAt"],
                        "2021-12-17T07:07:31.047747+00:00"
                    );
                    assert_eq!(r.json["schedule"]["meals"][0]["paused"], paused);
                    (status, Value::Null)
                })
                .await;
            }
            exchange(&listener, |r| {
                assert_eq!(r.path, "/prod/feeder/schedule/clear");
                assert_eq!(r.json, json!({"serial":"RF1C000001"}));
                (200, Value::Null)
            })
            .await;
        });
        let mut robot = feeder();
        assert!(robot.give_snack(&session).await.unwrap());
        let meal = json!({"meal_number":1});
        assert_eq!(
            robot.execute(&session, "pause_meal", &meal).await.unwrap(),
            true
        );
        let resume = json!({"meal_number":1,"paused":false});
        assert!(
            robot
                .execute(&session, "pause_meal", &resume)
                .await
                .is_err()
        );
        assert_eq!(robot.active_schedule().unwrap()["meals"][0]["paused"], true);
        assert_eq!(
            robot
                .execute(&session, "clear_schedule", &json!({}))
                .await
                .unwrap(),
            true
        );
        assert_eq!(robot.active_schedule().unwrap()["meals"], json!([]));
        server.await.unwrap();
    }
}
