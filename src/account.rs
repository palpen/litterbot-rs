use futures_util::future::join_all;
use serde_json::{Value, json};
use std::collections::HashSet;

use crate::{Error, Family, Pet, Result, Robot, RobotUpdate, Session, Subscription, Tokens};
use crate::{robot, session::V2};

const FAMILIES: [Family; 4] = [
    Family::LitterRobot3,
    Family::LitterRobot4,
    Family::LitterRobot5,
    Family::FeederRobot,
];

/// Account data and its authenticated cloud session.
pub struct Account {
    pub session: Session,
    pub user: Value,
    pub robots: Vec<Robot>,
    pub pets: Vec<Pet>,
    /// Failures from the latest discovery. Successful families are still loaded.
    pub discovery_errors: Vec<(Family, Error)>,
}

impl Account {
    pub fn new(session: Session) -> Self {
        Self {
            session,
            user: json!({}),
            robots: Vec::new(),
            pets: Vec::new(),
            discovery_errors: Vec::new(),
        }
    }

    pub async fn login(username: &str, password: &str) -> Result<Self> {
        let session = Session::new(None)?;
        session.login(username, password).await?;
        Ok(Self::new(session))
    }

    pub async fn from_tokens(tokens: Tokens) -> Result<Self> {
        let session = Session::new(Some(tokens))?;
        session.id_token().await?;
        Ok(Self::new(session))
    }

    pub fn user_id(&self) -> Result<String> {
        self.session.user_id()
    }

    pub fn get_robot_mut(&mut self, id: &str) -> Option<&mut Robot> {
        self.robots.iter_mut().find(|r| r.id() == id)
    }
    pub fn get_robot(&self, id: &str) -> Option<&Robot> {
        self.robots.iter().find(|r| r.id() == id)
    }
    pub fn get_pet(&self, id: &str) -> Option<&Pet> {
        self.pets.iter().find(|p| p.id() == id)
    }
    pub fn get_robots(&self, family: Family) -> impl Iterator<Item = &Robot> {
        self.robots.iter().filter(move |r| r.family == family)
    }

    pub async fn refresh_user(&mut self) -> Result<()> {
        let mut url = url::Url::parse(V2).expect("static endpoint");
        url.path_segments_mut()
            .unwrap()
            .extend(["users", &self.session.user_id()?]);
        let result = self.session.request("GET", url.as_str(), None, &[]).await?;
        if let (Some(data), Some(old)) = (result["user"].as_object(), self.user.as_object_mut()) {
            old.extend(data.clone());
        }
        Ok(())
    }

    pub async fn load_pets(&mut self) -> Result<()> {
        let pets = Pet::fetch_for_user(&self.session, &self.session.user_id()?).await?;
        for pet in pets {
            if let Some(old) = self.pets.iter_mut().find(|p| p.id() == pet.id()) {
                old.update(pet.data);
            } else {
                self.pets.push(pet);
            }
        }
        Ok(())
    }

    pub async fn load_robots(&mut self) -> Result<()> {
        self.load_families(&FAMILIES).await
    }

    /// Discover only the selected families. Retain their previous snapshots if a service fails.
    pub async fn load_families(&mut self, families: &[Family]) -> Result<()> {
        let mut seen = HashSet::new();
        let families: Vec<_> = families
            .iter()
            .copied()
            .filter(|f| seen.insert(*f))
            .collect();
        let results = join_all(families.iter().map(|f| robot::discover(&self.session, *f))).await;
        let mut next = Vec::new();
        self.discovery_errors.clear();
        for (family, result) in families.iter().copied().zip(results) {
            match result {
                Ok(rows) => {
                    for row in rows {
                        // Upstream includes records for deleted devices with a null serial.
                        let Ok(mut robot) = Robot::new(family, row) else {
                            continue;
                        };
                        let id = robot.id();
                        if id.is_empty() {
                            continue;
                        }
                        if let Some(mut existing) = self
                            .robots
                            .iter()
                            .find(|r| {
                                r.family == family && r.id() == id && r.serial() == robot.serial()
                            })
                            .cloned()
                        {
                            existing.update(robot.data)?;
                            robot = existing;
                        }
                        next.push(robot);
                    }
                }
                Err(e) => {
                    next.extend(self.robots.iter().filter(|r| r.family == family).cloned());
                    self.discovery_errors.push((family, e));
                }
            }
        }
        self.robots = next;
        if !families.is_empty() && families.len() == self.discovery_errors.len() {
            return Err(Error::Protocol(format!(
                "Discovery failed for every requested family ({})",
                self.discovery_errors[0].1
            )));
        }
        Ok(())
    }

    pub async fn refresh_robots(&mut self) -> Result<()> {
        for result in join_all(self.robots.iter_mut().map(|r| r.refresh(&self.session))).await {
            result?;
        }
        Ok(())
    }

    /// Subscribe to the current set of robots. Drop the subscription to stop all workers.
    pub fn subscribe(&self) -> Subscription {
        Subscription::new(&self.session, &self.robots)
    }

    pub fn apply_update(&mut self, update: RobotUpdate) -> Result<Option<&Robot>> {
        if let Some(r) = self
            .robots
            .iter_mut()
            .find(|r| r.family == update.family && r.id() == update.id)
        {
            r.update(update.data)?;
            Ok(Some(r))
        } else {
            Ok(None)
        }
    }
}
