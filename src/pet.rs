//! Pet profiles and weight measurements.
use crate::{Error, Result, Session};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const ENDPOINT: &str = "https://pet-profile.iothings.site/graphql/";
const FIELDS: &str = "{ petId userId createdAt name type gender weight weightLastUpdated lastWeightReading breeds age birthday adoptionDate profileImage { imagePath s3ImageURL } diet personality isFixed environmentType healthConcerns isHealthy isActive whiskerProducts petTagAssigned { petTag { petTagId } } weightIdFeatureEnabled weightHistory { weight timestamp } weightHistoryErrorType isDeceased dateOfDeath }";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightMeasurement {
    pub timestamp: DateTime<Utc>,
    pub weight: f64,
}

#[derive(Clone, Debug)]
pub struct Pet {
    pub data: Value,
    pub weight_history: Vec<WeightMeasurement>,
}

fn measurements(rows: &Value) -> Vec<WeightMeasurement> {
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let stamp = &row["timestamp"];
            let timestamp = match stamp.as_str() {
                Some(s) => DateTime::parse_from_rfc3339(s)
                    .ok()
                    .map(|t| t.to_utc())
                    .or_else(|| s.parse::<NaiveDateTime>().ok().map(|t| t.and_utc()))?,
                None => DateTime::from_timestamp_millis((stamp.as_f64()? * 1000.) as i64)?,
            };
            Some(WeightMeasurement {
                timestamp,
                weight: row["weight"].as_f64()?,
            })
        })
        .collect()
}

async fn query(session: &Session, doc: String, vars: Value, key: &str) -> Result<Value> {
    let response = session
        .request(
            "POST",
            ENDPOINT,
            Some(&json!({"query":doc,"variables":vars})),
            &[],
        )
        .await?;
    Ok(response["data"][key].clone())
}

impl Pet {
    pub fn new(data: Value) -> Result<Self> {
        if data["petId"].as_str().is_none_or(|id| id.trim().is_empty()) {
            return Err(Error::Protocol("Pet profile has no petId".into()));
        }
        let weight_history = measurements(&data["weightHistory"]);
        Ok(Self {
            data,
            weight_history,
        })
    }
    pub fn id(&self) -> &str {
        self.data["petId"].as_str().unwrap_or_default()
    }
    pub fn name(&self) -> &str {
        self.data["name"].as_str().unwrap_or_default()
    }
    pub fn estimated_weight(&self) -> Option<f64> {
        self.data["weight"].as_f64()
    }
    pub fn last_weight_reading(&self) -> Option<f64> {
        self.data["lastWeightReading"].as_f64()
    }
    pub fn weight(&self) -> Option<f64> {
        self.last_weight_reading()
            .filter(|w| *w != 0.)
            .or_else(|| self.estimated_weight())
    }
    fn known(&self, key: &str, choices: &[&str]) -> Option<&str> {
        self.data[key].as_str().filter(|v| choices.contains(v))
    }
    pub fn pet_type(&self) -> Option<&str> {
        self.known("type", &["CAT", "DOG"])
    }
    pub fn gender(&self) -> Option<&str> {
        self.known("gender", &["FEMALE", "MALE"])
    }
    pub fn diet(&self) -> Option<&str> {
        self.known("diet", &["WET_FOOD", "DRY_FOOD", "BOTH"])
    }
    pub fn environment_type(&self) -> Option<&str> {
        self.known("environmentType", &["INDOOR", "OUTDOOR", "BOTH"])
    }
    pub fn breeds(&self) -> Option<Vec<&str>> {
        Some(
            self.data["breeds"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect(),
        )
    }
    pub fn breed(&self) -> String {
        match self.breeds().as_deref() {
            Some([breed]) => breed
                .split('_')
                .flat_map(str::split_whitespace)
                .map(|word| {
                    let mut chars = word.chars();
                    chars
                        .next()
                        .map(|c| format!("{}{}", c.to_uppercase(), chars.as_str().to_lowercase()))
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(" "),
            Some([_, _, ..]) => "Mixed-breed".into(),
            _ => "Unknown".into(),
        }
    }
    pub fn personality(&self) -> Vec<&str> {
        self.data["personality"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| match s {
                "AFFECTIONATE" => "affectionate",
                "ANXIOUS" => "anxious",
                "BOSSY" => "bossy",
                "CURIOUS" => "curious",
                "FRIENDLY" => "friendly with other pets",
                "HUNTER" => "hunter",
                "INDEPENDENT" => "independent",
                "LAID_BACK" => "laid-back",
                "PLAYFUL" => "playful",
                "PREFERS_TO_BE_ALONE" => "prefers to be alone",
                "SHY" => "shy",
                "VOCAL" => "vocal",
                _ => s,
            })
            .collect()
    }
    pub fn age(&self) -> Option<i64> {
        self.data["age"].as_i64()
    }
    fn date(&self, field: &str) -> Option<NaiveDate> {
        self.data[field].as_str()?.split('T').next()?.parse().ok()
    }
    pub fn birthday(&self) -> Option<NaiveDate> {
        self.date("birthday")
    }
    pub fn adoption_date(&self) -> Option<NaiveDate> {
        self.date("adoptionDate")
    }
    pub fn deceased_date(&self) -> Option<NaiveDate> {
        self.date("dateOfDeath")
    }
    pub fn image_url(&self) -> Option<&str> {
        self.data.pointer("/profileImage/s3ImageURL")?.as_str()
    }
    pub fn pet_tag_id(&self) -> Option<&str> {
        self.data
            .pointer("/petTagAssigned/petTag/petTagId")?
            .as_str()
    }
    pub fn health_concerns(&self) -> Option<Vec<&str>> {
        Some(
            self.data["healthConcerns"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect(),
        )
    }
    pub fn is_active(&self) -> bool {
        self.data["isActive"].as_bool().unwrap_or_default()
    }
    pub fn is_deceased(&self) -> bool {
        self.data["isDeceased"].as_bool().unwrap_or_default()
    }
    pub fn is_healthy(&self) -> bool {
        self.data["isHealthy"].as_bool().unwrap_or_default()
    }
    pub fn is_fixed(&self) -> bool {
        self.data["isFixed"].as_bool().unwrap_or_default()
    }
    pub fn weight_id_feature_enabled(&self) -> bool {
        self.data["weightIdFeatureEnabled"]
            .as_bool()
            .unwrap_or_default()
    }
    pub fn summary(&self) -> Value {
        json!({"id":self.id(),"name":self.name(),"pet_type":self.pet_type(),"gender":self.gender(),
               "weight":self.weight(),"breeds":self.breeds(),"is_active":self.is_active()})
    }
    pub fn get_visits_since(&self, start: DateTime<Utc>) -> usize {
        self.weight_history
            .iter()
            .filter(|w| w.timestamp >= start)
            .count()
    }
    pub(crate) fn update(&mut self, data: Value) {
        if let Some(history) = data.get("weightHistory") {
            self.weight_history = measurements(history);
        }
        if let (Some(old), Value::Object(new)) = (self.data.as_object_mut(), data) {
            old.extend(new);
        }
    }
    pub async fn fetch_for_user(session: &Session, user: &str) -> Result<Vec<Self>> {
        Self::list(session, user, FIELDS).await
    }

    pub(crate) async fn fetch_summaries(session: &Session, user: &str) -> Result<Vec<Self>> {
        Self::list(
            session,
            user,
            "{ petId name type gender weight lastWeightReading breeds isActive }",
        )
        .await
    }

    async fn list(session: &Session, user: &str, fields: &str) -> Result<Vec<Self>> {
        let rows = query(
            session,
            format!(
                "query GetPetsByUser($userId:String!) {{ getPetsByUser(userId:$userId) {fields} }}"
            ),
            json!({"userId":user}),
            "getPetsByUser",
        )
        .await?;
        let mut ids = std::collections::HashSet::new();
        let Value::Array(rows) = rows else {
            return Err(Error::Protocol("Expected pet list".into()));
        };
        rows.into_iter()
            .map(|row| {
                let pet = Self::new(row)?;
                if !ids.insert(pet.id().to_owned()) {
                    return Err(Error::Protocol("Duplicate pet identifier".into()));
                }
                Ok(pet)
            })
            .collect()
    }
    pub async fn fetch_by_id(session: &Session, id: &str) -> Result<Option<Self>> {
        let row = query(
            session,
            format!(
                "query GetPetByPetId($petId:String!) {{ getPetByPetId(petId:$petId) {FIELDS} }}"
            ),
            json!({"petId":id}),
            "getPetByPetId",
        )
        .await?;
        if row.is_null() {
            Ok(None)
        } else {
            Ok(Some(Self::new(row)?))
        }
    }
    pub async fn refresh(&mut self, session: &Session) -> Result<()> {
        if let Some(pet) = Self::fetch_by_id(session, self.id()).await? {
            self.update(pet.data);
        }
        Ok(())
    }
    pub async fn fetch_weight_history(
        &mut self,
        session: &Session,
        limit: u32,
    ) -> Result<Vec<WeightMeasurement>> {
        if limit == 0 || limit > i32::MAX as u32 {
            return Err(Error::Invalid(
                "limit must be a positive GraphQL Int".into(),
            ));
        }
        let rows = query(session,"query GetWeightHistoryByPetId($petId:String!, $limit:Int) { getWeightHistoryByPetId(petId:$petId, limit:$limit) {weight timestamp} }".into(),
            json!({"petId":self.id(),"limit":limit}), "getWeightHistoryByPetId").await?;
        self.weight_history = measurements(&rows);
        Ok(self.weight_history.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_preserves_unknown_traits_and_parses_histories() {
        let pet = Pet::new(json!({"petId":"p","name":"Cat","type":"CAT","gender":"FEMALE","weight":8.5,"lastWeightReading":8.6,
            "breeds":["british_shorthair"],"personality":["LAID_BACK","FUTURE",null],
            "weightHistory":[{"timestamp":"2024-04-17T12:35:42Z","weight":8.68},{"timestamp":"2024-04-17T08:00:00","weight":8.64}]
        })).unwrap();
        assert_eq!(pet.breed(), "British Shorthair");
        assert_eq!(pet.personality(), ["laid-back", "FUTURE"]);
        assert_eq!(pet.summary()["weight"], 8.6);
        assert_eq!(
            pet.get_visits_since("2024-04-17T09:00:00Z".parse().unwrap()),
            1
        );
    }
}
