//! Asynchronous client for Whisker connected litter boxes, feeders and pet profiles.
mod account;
pub mod camera;
mod monitor;
pub mod pet;
pub mod robot;
mod session;
pub use account::Account;
pub use monitor::{RobotUpdate, Subscription};
pub use pet::{Pet, WeightMeasurement};
pub use robot::{Family, Robot};
pub use session::{Session, Tokens};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Authentication failed: {0}")]
    Auth(String),
    #[error("Invalid command or argument: {0}")]
    Invalid(String),
    #[error("Unexpected response: {0}")]
    Protocol(String),
    #[error("Unsupported operation: {0}")]
    Unsupported(String),
    #[error("Service returned HTTP {0}")]
    Status(reqwest::StatusCode),
    #[error("Incomplete camera inventory after {loaded} clips: {source}")]
    CameraPartial {
        loaded: usize,
        #[source]
        source: Box<Error>,
    },
    #[error("HTTP request failed")]
    Http(#[source] reqwest::Error),
    #[error("Invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

pub(crate) const API_KEY: &str = "p7ndMoj61npRZP5CVz9v4Uj0bG769xy6758QRBPb";

#[cfg(test)]
mod account_tests;
