use super::*;
use chrono::{NaiveDate, NaiveDateTime, SecondsFormat};
use reqwest::Url;

pub(super) const LR3: &str = "https://v2.api.whisker.iothings.site";
pub(super) const LR4: &str = "https://lr4.iothings.site/graphql";
pub(super) const LR5: &str = "https://ub.prod.iothings.site";
pub(super) const FEEDER: &str = "https://cognito.hasura.iothings.site/v1/graphql";

pub fn feeder_model() -> String {
    let since = (Utc::now() - Duration::days(1)).to_rfc3339();
    let filter = format!(
        r#"(order_by: {{timestamp: desc}}, where: {{_and: [{{status: {{_eq: dispensed}}}}, {{timestamp: {{_gte: "{since}"}}}}]}})"#
    );
    format!(
        "{{ id name serial timezone isEighthCupEnabled created_at household_id state {{ id info updated_at active_schedule {{ id name meals created_at }} }} feeding_snack{filter} {{ timestamp amount }} feeding_meal{filter} {{ timestamp amount meal_name meal_number meal_total_portions }} }}"
    )
}

pub(super) fn url(base: &str, segments: &[&str]) -> Result<Url> {
    let mut url = Url::parse(base).map_err(|e| Error::Invalid(e.to_string()))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| Error::Invalid("Invalid base URL".into()))?;
        for &segment in segments {
            if matches!(segment, "" | "." | "..") {
                return Err(Error::Invalid("Invalid identifier in API path".into()));
            }
            path.push(segment);
        }
    }
    Ok(url)
}

pub(super) async fn graphql(
    session: &Session,
    url: &str,
    query: &str,
    variables: Value,
    field: &str,
) -> Result<Value> {
    let mut req = json!({"query":query});
    if !variables.is_null() {
        req["variables"] = variables;
    }
    let mut data = session.request("POST", url, Some(&req), &[]).await?;
    if data
        .get("errors")
        .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
    {
        return Err(Error::Protocol("GraphQL request failed".into()));
    }
    data.get_mut("data")
        .and_then(|d| d.get_mut(field))
        .map(Value::take)
        .filter(|v| !v.is_null())
        .ok_or_else(|| unsupported_response(field))
}

pub async fn discover(session: &Session, family: Family) -> Result<Vec<Value>> {
    let response = match family {
        Family::LitterRobot3 => {
            let path = url(LR3, &["users", &session.user_id()?, "robots"])?;
            session.request("GET", path.as_str(), None, &[]).await?
        }
        Family::LitterRobot4 => {
            let query = format!(
                "query GetLR4($userId: String!) {{ getLitterRobot4ByUser(userId: $userId) {LR4_MODEL} }}"
            );
            graphql(
                session,
                LR4,
                &query,
                json!({"userId": session.user_id()?}),
                "getLitterRobot4ByUser",
            )
            .await?
        }
        Family::LitterRobot5 => {
            session
                .request("GET", &format!("{LR5}/robots"), None, &[])
                .await?
        }
        Family::FeederRobot => {
            let query = format!("query GetFeeders {{ feeder_unit {} }}", feeder_model());
            graphql(session, FEEDER, &query, Value::Null, "feeder_unit").await?
        }
    };
    let Value::Array(robots) = response else {
        return Err(unsupported_response("robot list"));
    };
    if robots.iter().any(|row| !row.is_object()) {
        return Err(unsupported_response("robot record"));
    }
    Ok(robots)
}

impl Robot {
    pub async fn refresh(&mut self, session: &Session) -> Result<()> {
        let snapshot = self.fetch_snapshot(session).await?;
        self.update(snapshot)
    }

    pub(crate) async fn fetch_snapshot(&self, session: &Session) -> Result<Value> {
        let response = match self.family {
            Family::LitterRobot3 => {
                let path = self.lr3_url(session, &[])?;
                session.request("GET", path.as_str(), None, &[]).await?
            }
            Family::LitterRobot4 => {
                let query = format!(
                    "query GetLR4($serial: String!) {{ getLitterRobot4BySerial(serial: $serial) {LR4_MODEL} }}"
                );
                graphql(
                    session,
                    LR4,
                    &query,
                    json!({"serial":self.serial()}),
                    "getLitterRobot4BySerial",
                )
                .await?
            }
            Family::LitterRobot5 => {
                let path = url(LR5, &["robots", self.serial()])?;
                session.request("GET", path.as_str(), None, &[]).await?
            }
            Family::FeederRobot => {
                let query = format!(
                    "query GetFeeder($id: Int!) {{ feeder_unit_by_pk(id: $id) {} }}",
                    feeder_model()
                );
                let id = integer(&self.data["id"])
                    .ok_or_else(|| Error::Invalid("Invalid feeder id".into()))?;
                graphql(
                    session,
                    FEEDER,
                    &query,
                    json!({"id":id}),
                    "feeder_unit_by_pk",
                )
                .await?
            }
        };
        if !response.is_object() {
            return Err(unsupported_response("robot snapshot"));
        }
        Ok(response)
    }
}

pub(super) fn timestamp(v: &Value) -> Option<DateTime<Utc>> {
    if let Some(n) = v.as_f64().filter(|n| *n != 0.0) {
        return DateTime::from_timestamp_micros((n * 1e6) as i64);
    }
    let s = v.as_str()?.trim().replace(' ', "T");
    DateTime::parse_from_rfc3339(&s)
        .ok()
        .map(|t| t.to_utc())
        .or_else(|| {
            NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|n| n.and_utc())
        })
        .or_else(|| {
            NaiveDate::parse_from_str(&s, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|n| n.and_utc())
        })
}

pub(super) fn datetime_str(v: DateTime<Utc>) -> String {
    v.to_rfc3339_opts(
        if v.timestamp_subsec_micros() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        },
        false,
    )
}

pub(super) fn activities(data: &Value, parse: impl Fn(&Value) -> String) -> Result<Value> {
    let entries = data
        .as_array()
        .ok_or_else(|| unsupported_response("activity list"))?;
    let rows = entries.iter().map(|entry| {
        let time = timestamp(&entry["timestamp"])
            .ok_or_else(|| unsupported_response("activity timestamp"))?;
        let mut activity = json!({
            "timestamp": datetime_str(time).replace('T', " "),
            "action": parse(entry)
        });
        if entry["type"] == "PET_VISIT" {
            activity["event_id"] = json!(entry["eventId"].as_str());
            activity["pet_id"] = json!(
                entry["petId"]
                    .as_str()
                    .or_else(|| entry["petVisit"]["petId"].as_str())
            );
        }
        Ok(activity)
    });
    Ok(Value::Array(rows.collect::<Result<Vec<_>>>()?))
}
pub(super) fn insights(data: &Value, key: &str) -> Result<Value> {
    let history = data["cycleHistory"]
        .as_array()
        .ok_or_else(|| unsupported_response("insights"))?;
    let rows = history
        .iter()
        .map(|v| json!({"date":v["date"],"cycles":v[key]}))
        .collect::<Vec<_>>();
    Ok(
        json!({"total_cycles":data["totalCycles"],"average_cycles":data["averageCycles"],"total_days":rows.len(),"cycle_history":rows}),
    )
}
