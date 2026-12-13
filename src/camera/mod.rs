//! Litter-Robot 5 Pro camera inventory, recordings and WebRTC signaling.
mod download;
mod signaling;
pub use signaling::{CameraSignalingRelay, IceCandidate, RelayEvent};
#[cfg(feature = "camera")]
mod media;
#[cfg(feature = "camera")]
pub use media::{DecodedTrack, MediaFrame};
#[cfg(feature = "camera")]
mod stream;
#[cfg(feature = "camera")]
pub use stream::CameraStream;

use crate::{Error, Family, Result, Robot, Session};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use url::Url;

const WATFORD_API: &str = "https://watford.ienso-dev.com";
const SIGNALING: &str = "wss://watford.ienso-dev.com/api/signaling";
const SETTINGS_API: &str = "https://7mnuil943l.execute-api.us-east-1.amazonaws.com/prod/v1";
const INVENTORY_API: &str = "https://rrntg65uwf.execute-api.us-east-1.amazonaws.com/prod/v1";
const FRONT: &str = "sensor_0_1080p";
const GLOBE: &str = "sensor_1_720p";
pub const MAX_VIDEO_PAGES: usize = 50;
const MAX_VIDEO_ITEMS: usize = 10_000;

fn require_success(response: Response) -> Result<Response> {
    if !response.status().is_success() {
        return Err(Error::Status(response.status()));
    }
    Ok(response)
}

async fn camera_json(response: Response) -> Result<Value> {
    let body = crate::session::read_body(require_success(response)?).await?;
    serde_json::from_slice(&body)
        .map_err(|_| Error::Protocol("Invalid camera JSON response".into()))
}

/// Build a URL with each opaque device or clip ID encoded as a single segment.
fn endpoint(base: &str, segments: &[&str]) -> Result<Url> {
    let mut url =
        Url::parse(base).map_err(|_| Error::Protocol("Invalid camera endpoint".into()))?;
    let mut path = url
        .path_segments_mut()
        .map_err(|_| Error::Protocol("Invalid camera endpoint".into()))?;
    path.pop_if_empty();
    for segment in segments {
        if segment.is_empty() || matches!(*segment, "." | "..") {
            return Err(Error::Invalid("Empty or invalid camera resource ID".into()));
        }
        path.push(segment);
    }
    drop(path);
    Ok(url)
}

fn string(value: &Value, key: &str) -> Option<String> {
    value[key].as_str().map(str::to_owned)
}

fn resource_id(value: &Value) -> String {
    match &value["id"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    if let Some(seconds) = value.as_f64() {
        return DateTime::from_timestamp_millis((seconds * 1000.0).round() as i64);
    }
    let s = value.as_str()?;
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.to_utc())
        .or_else(|| s.parse::<NaiveDateTime>().ok().map(|dt| dt.and_utc()))
}

/// The session token, TURN credentials and raw response are confidential.
/// Do not log the session or its signaling URL.
#[derive(Clone)]
pub struct CameraSession {
    pub session_id: String,
    pub session_token: String,
    pub session_expiration: Option<DateTime<Utc>>,
    pub signaling_url: String,
    pub turn_servers: Vec<Value>,
    pub raw: Value,
    #[cfg(test)]
    loopback: Option<std::net::SocketAddr>,
}

impl CameraSession {
    pub fn from_response(raw: Value) -> Self {
        let turn_servers = ["turnServer", "turnCredentials", "iceServers"]
            .iter()
            .find_map(|key| match &raw[*key] {
                Value::Array(a) => Some(a.clone()),
                value @ Value::Object(_) => Some(vec![value.clone()]),
                _ => None,
            })
            .unwrap_or_default();
        Self {
            session_id: string(&raw, "sessionId").unwrap_or_default(),
            session_token: string(&raw, "sessionToken").unwrap_or_default(),
            session_expiration: timestamp(&raw["sessionExpiration"]),
            signaling_url: string(&raw, "signalingURL").unwrap_or_else(|| SIGNALING.into()),
            turn_servers,
            raw,
            #[cfg(test)]
            loopback: None,
        }
    }

    #[cfg(test)]
    fn local_test_session(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        let mut session = Self::from_response(json!({
            "sessionId":"test-session", "sessionToken":"test-only", "sessionExpiration":4102444800u64
        }));
        session.loopback = Some(address);
        session
    }

    fn validate(&self) -> Result<Url> {
        if self.session_id.trim().is_empty()
            || self.session_token.trim().is_empty()
            || self.is_expired()
        {
            return Err(Error::Protocol(
                "Missing or expired camera credentials".into(),
            ));
        }
        let url = Url::parse(&self.signaling_url)
            .map_err(|_| Error::Protocol("Invalid signaling URL".into()))?;
        if url.scheme() != "wss"
            || url.host_str() != Some("watford.ienso-dev.com")
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/api/signaling"
            || url.fragment().is_some()
            || url
                .query_pairs()
                .any(|(key, _)| key.eq_ignore_ascii_case("accessToken"))
        {
            return Err(Error::Protocol(
                "Untrusted camera signaling destination".into(),
            ));
        }
        validate_ice(&self.turn_servers)?;
        Ok(url)
    }

    /// The returned URL includes a bearer credential required by the signaling protocol.
    pub fn ws_url(&self) -> Result<Url> {
        let mut url = self.validate()?;
        #[cfg(test)]
        if let Some(addr) = self.loopback {
            url = Url::parse(&format!("ws://{addr}")).expect("loopback test address");
        }
        url.query_pairs_mut()
            .append_pair("accessToken", &self.session_token);
        Ok(url)
    }

    pub fn is_expired(&self) -> bool {
        self.session_expiration
            .is_none_or(|time| Utc::now() >= time)
    }
}

// Only accept relay and discovery endpoints matching the pinned camera fixture.
// Parse every alias, even when another alias takes priority in the WebRTC client.
fn validate_ice(servers: &[Value]) -> Result<()> {
    let invalid = || Error::Protocol("Unexpected camera ICE server".into());
    for server in servers {
        if !server.is_object() {
            return Err(invalid());
        }
        for key in ["turnUrl", "stunUrl", "urls", "uris"] {
            let Some(value) = server.get(key) else {
                continue;
            };
            let urls = value
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(value));
            for url in urls {
                if !matches!(
                    url.as_str(),
                    Some(
                        "turn:coturn.watford-prod.ienso-dev.com:443?transport=tcp"
                            | "turns:coturn.watford-prod.ienso-dev.com:443?transport=tcp"
                            | "stun:coturn.watford-prod.ienso-dev.com:3478"
                    )
                ) {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(())
}

pub struct VideoClip {
    pub id: String,
    pub thumbnail_url: Option<String>,
    pub event_type: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub raw: Value,
}

impl VideoClip {
    pub fn from_response(raw: Value) -> Self {
        Self {
            id: resource_id(&raw),
            thumbnail_url: string(&raw, "videoThumbnail"),
            event_type: string(&raw, "eventType"),
            created_at: timestamp(&raw["createdAt"]),
            raw,
        }
    }
}

pub struct VideoPlayback {
    pub clip_id: String,
    pub hls_url: Option<String>,
    pub cookies: BTreeMap<String, String>,
    pub raw: Value,
}

pub struct VideoChunk {
    pub id: String,
    pub download_url: String,
}

impl VideoPlayback {
    pub fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn chunks(&self) -> Vec<VideoChunk> {
        self.raw["chunks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|chunk| {
                let url = chunk["downloadUrl"].as_str()?.trim();
                (!url.is_empty()).then(|| VideoChunk {
                    id: resource_id(chunk),
                    download_url: url.to_owned(),
                })
            })
            .collect()
    }
}

pub fn local_timezone_name() -> String {
    fn valid(name: &str) -> bool {
        name == "UTC"
            || (name.contains('/')
                && name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name.split('/').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+' | b'-'))
                }))
    }
    if let Ok(tz) = std::env::var("TZ") {
        let name = tz.trim_start_matches(':');
        if valid(name) {
            return name.into();
        }
    }
    if let Ok(path) = std::fs::canonicalize("/etc/localtime")
        && let Some((_, name)) = path.to_string_lossy().split_once("zoneinfo/")
        && valid(name)
    {
        return name.into();
    }
    "UTC".into()
}

#[derive(Clone)]
pub struct CameraClient {
    session: Session,
    device_id: String,
    api_key: Option<String>,
    timezone: Option<String>,
    media_origins: HashSet<url::Origin>,
}

fn http_error(error: reqwest::Error) -> Error {
    // Request URLs may include signed query strings.
    Error::Protocol(error.without_url().to_string())
}

impl CameraClient {
    pub fn new(session: Session, device_id: &str, api_key: Option<&str>) -> Self {
        Self {
            session,
            device_id: device_id.into(),
            api_key: api_key.map(str::to_owned),
            timezone: None,
            media_origins: HashSet::new(),
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    async fn request(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        settings_auth: bool,
    ) -> Result<Response> {
        // Validate before attaching account credentials or applying the test-only route.
        let trusted = if settings_auth {
            &[SETTINGS_API, INVENTORY_API][..]
        } else {
            &[WATFORD_API][..]
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || !trusted
                .iter()
                .any(|base| Url::parse(base).is_ok_and(|u| u.origin() == url.origin()))
        {
            return Err(Error::Invalid("Untrusted camera API endpoint".into()));
        }
        let dest = self.session.route(url.as_str())?;
        let build = |token: &str| -> Result<reqwest::RequestBuilder> {
            let mut req = self
                .session
                .http()
                .request(method.clone(), dest.clone())
                .bearer_auth(token);
            if settings_auth && let Some(key) = &self.api_key {
                let mut header = reqwest::header::HeaderValue::from_str(key)
                    .map_err(|_| Error::Invalid("Invalid camera API key".into()))?;
                header.set_sensitive(true);
                req = req.header("x-api-key", header);
            }
            if let Some(value) = body {
                req = req.json(value);
            }
            Ok(req)
        };
        let token = self.session.id_token().await?;
        let response = build(&token)?.send().await.map_err(http_error)?;
        // The Watford session-creation GET can start the camera. Never replay it.
        if response.status() == StatusCode::UNAUTHORIZED && method == Method::GET && settings_auth {
            drop(response);
            let fresh = self.session.refresh_after_unauthorized(&token).await?;
            return build(&fresh)?.send().await.map_err(http_error);
        }
        Ok(response)
    }

    async fn get(&self, url: Url) -> Result<Value> {
        let resp = self.request(Method::GET, url, None, true).await?;
        camera_json(resp).await
    }

    fn device_url(&self, base: &str, suffix: &[&str]) -> Result<Url> {
        let mut path = vec!["cameras", &self.device_id];
        path.extend_from_slice(suffix);
        endpoint(base, &path)
    }

    pub async fn generate_session(&self, auto_start: bool) -> Result<CameraSession> {
        let mut url = endpoint(
            WATFORD_API,
            &[
                "api",
                "device-manager",
                "client",
                "generate-session",
                &self.device_id,
            ],
        )?;
        url.query_pairs_mut()
            .append_pair("autoStart", if auto_start { "true" } else { "false" });
        if !self.validate_device_ownership().await? {
            return Err(Error::Auth("Camera ownership was not confirmed".into()));
        }
        let raw = camera_json(self.request(Method::GET, url, None, false).await?).await?;
        let session = CameraSession::from_response(raw);
        session.validate()?;
        Ok(session)
    }

    pub async fn validate_device_ownership(&self) -> Result<bool> {
        let url = endpoint(INVENTORY_API, &["auth", "validate-token"])?;
        let body = json!({"device_id":self.device_id,"validation_type":"device_ownership"});
        let resp = self.request(Method::POST, url, Some(&body), true).await?;
        if matches!(
            resp.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Ok(false);
        }
        require_success(resp)?;
        Ok(true)
    }

    pub async fn get_settings(&self, settings_type: &str) -> Result<Option<Value>> {
        let url = self.device_url(SETTINGS_API, &["reported-settings", settings_type])?;
        let data = self.get(url).await?;
        Ok(data["reportedSettings"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|doc| doc["settingsType"] == settings_type)
            .and_then(|doc| doc.get("data"))
            .filter(|inner| inner.is_object())
            .cloned())
    }

    async fn patch_settings(&self, settings_type: &str, payload: Value) -> Result<bool> {
        let url = self.device_url(SETTINGS_API, &["desired-settings", settings_type])?;
        require_success(
            self.request(Method::PATCH, url, Some(&payload), true)
                .await?,
        )?;
        Ok(true)
    }

    pub async fn get_video_settings(&self) -> Result<Option<Value>> {
        self.get_settings("videoSettings").await
    }
    pub async fn get_audio_settings(&self) -> Result<Option<Value>> {
        self.get_settings("audioSettings").await
    }

    pub async fn set_camera_canvas(&self, canvas: &str) -> Result<bool> {
        self.patch_settings(
            "videoSettings",
            json!({"streams":{"live-view":{"canvas":canvas}},
            "timestamp":Utc::now().format("%Y-%m-%dT%H:%M:%S.000Z").to_string()}),
        )
        .await
    }

    pub async fn get_camera_canvas(&self) -> Result<Option<String>> {
        Ok(self
            .get_video_settings()
            .await?
            .and_then(|v| string(&v["streams"]["live-view"], "canvas")))
    }

    pub async fn get_camera_view(&self) -> Result<Option<&'static str>> {
        Ok(match self.get_camera_canvas().await?.as_deref() {
            Some(FRONT) => Some("front"),
            Some(GLOBE) => Some("globe"),
            _ => None,
        })
    }

    pub async fn set_camera_view(&self, view: &str) -> Result<bool> {
        let canvas = match view.trim().to_ascii_lowercase().as_str() {
            "front" => FRONT,
            "globe" => GLOBE,
            _ => return Err(Error::Invalid("Camera view must be front or globe".into())),
        };
        self.set_camera_canvas(canvas).await
    }

    async fn request_audio(&self, enabled: bool) -> Result<()> {
        self.patch_settings(
            "audioSettings",
            json!({"audio_in":{"global":{"mute":!enabled}}}),
        )
        .await?;
        Ok(())
    }

    async fn read_audio(&self) -> Result<Option<bool>> {
        Ok(self
            .get_audio_settings()
            .await?
            .and_then(|settings| settings["audio_in"]["global"]["mute"].as_bool())
            .map(|mute| !mute))
    }

    /// Requests a microphone change and checks the device's reported mute state.
    /// If the setting is still pending, refresh the reported settings before retrying.
    pub async fn set_audio_enabled(&self, enabled: bool) -> Result<bool> {
        self.request_audio(enabled).await?;
        confirm_audio(enabled, self.read_audio().await)
    }

    pub async fn get_camera_info(&self) -> Result<Option<Value>> {
        let data = self.get(self.device_url(INVENTORY_API, &[])?).await?;
        if !data.is_object() {
            return Err(Error::Protocol("Expected camera metadata".into()));
        }
        Ok(Some(data))
    }

    pub async fn get_camera_status(&self) -> Result<Option<String>> {
        Ok(self
            .get_camera_info()
            .await?
            .and_then(|v| string(&v, "status")))
    }

    pub async fn get_events(&self, limit: Option<usize>) -> Result<Vec<Value>> {
        let mut url = self.device_url(INVENTORY_API, &["events"])?;
        if let Some(n) = limit {
            url.query_pairs_mut().append_pair("limit", &n.to_string());
        }
        let Value::Array(mut events) = self.get(url).await? else {
            return Err(Error::Protocol("Expected camera events".into()));
        };
        if events.iter().any(|event| !event.is_object()) {
            return Err(Error::Protocol("Malformed camera event".into()));
        }
        events.truncate(limit.unwrap_or(usize::MAX));
        Ok(events)
    }

    /// Returns clips in service order, up to the requested limit or page count.
    /// A later failed page returns `Error::CameraPartial`, never a truncated success.
    pub async fn get_videos(
        &self,
        date: Option<NaiveDate>,
        limit: Option<usize>,
        timezone: Option<&str>,
        max_pages: usize,
    ) -> Result<Vec<VideoClip>> {
        if !(1..=MAX_VIDEO_PAGES).contains(&max_pages) {
            return Err(Error::Invalid(format!(
                "Expected 1 to {MAX_VIDEO_PAGES} camera pages"
            )));
        }
        let mut url = self.device_url(INVENTORY_API, &["videos"])?;
        if let Some(date) = date {
            url.path_segments_mut()
                .expect("HTTP URL")
                .push(&date.to_string());
        }
        let tz = timezone
            .or(self.timezone.as_deref())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(local_timezone_name);
        let mut clips = Vec::new();
        let mut seen = HashSet::new();
        let limit = limit.unwrap_or(usize::MAX);
        for page in 1..=max_pages {
            if clips.len() == limit {
                break;
            }
            url.query_pairs_mut()
                .clear()
                .append_pair("page", &page.to_string())
                .append_pair("timezone", &tz);
            let failure = |loaded: usize, source: Error| {
                if page == 1 {
                    source
                } else {
                    Error::CameraPartial {
                        loaded,
                        source: Box::new(source),
                    }
                }
            };
            let data = self
                .get(url.clone())
                .await
                .map_err(|e| failure(clips.len(), e))?;
            let Value::Array(items) = data else {
                return Err(failure(
                    clips.len(),
                    Error::Protocol("Expected camera clips".into()),
                ));
            };
            let previous = clips.len();
            for item in items {
                let clip = VideoClip::from_response(item);
                if clip.id.trim().is_empty() {
                    return Err(failure(
                        clips.len(),
                        Error::Protocol("Missing camera clip ID".into()),
                    ));
                }
                if seen.insert(clip.id.clone()) {
                    if clips.len() >= MAX_VIDEO_ITEMS {
                        return Err(failure(
                            clips.len(),
                            Error::Protocol("Camera clip limit exceeded".into()),
                        ));
                    }
                    clips.push(clip);
                }
                if clips.len() == limit {
                    break;
                }
            }
            if clips.len() == previous {
                break;
            }
        }
        Ok(clips)
    }

    pub async fn get_video_playback(&self, clip_id: &str) -> Result<Option<VideoPlayback>> {
        let url = endpoint(INVENTORY_API, &["camera-videos", clip_id])?;
        let resp = self.request(Method::GET, url, None, true).await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = require_success(resp)?;
        let cookies = resp
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|header| header.to_str().ok()?.split(';').next()?.split_once('='))
            .filter(|(key, _)| key.starts_with("CloudFront-"))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let raw = camera_json(resp).await?;
        self.validate_playback(&raw)?;
        Ok(Some(VideoPlayback {
            clip_id: clip_id.into(),
            hls_url: string(&raw, "hlsUrl"),
            cookies,
            raw,
        }))
    }
}

fn confirm_audio(desired: bool, reported: Result<Option<bool>>) -> Result<bool> {
    match reported {
        Ok(Some(value)) if value == desired => Ok(true),
        Ok(Some(_)) => Err(Error::Protocol(
            "Audio change requested but camera still reports the opposite state".into(),
        )),
        _ => Err(Error::Protocol(
            "Audio change requested but microphone state is unconfirmed".into(),
        )),
    }
}

impl Robot {
    fn camera_id(&self) -> Option<&str> {
        (self.family == Family::LitterRobot5)
            .then(|| self.data["cameraMetadata"]["deviceId"].as_str())
            .flatten()
            .filter(|id| !id.is_empty())
    }

    pub fn has_camera(&self) -> bool {
        self.camera_id().is_some()
    }

    pub fn camera_client(&self, session: &Session) -> Result<CameraClient> {
        let device = self
            .camera_id()
            .ok_or_else(|| Error::Unsupported("This robot has no camera".into()))?;
        let mut camera = CameraClient::new(session.clone(), device, Some(crate::API_KEY));
        camera.timezone = self.timezone().map(str::to_owned);
        Ok(camera)
    }

    /// Success requires a matching readback from the reported settings API.
    pub async fn set_camera_audio(&mut self, session: &Session, enabled: bool) -> Result<bool> {
        let camera = self.camera_client(session)?;
        self.data["cameraAudioPending"] = enabled.into();
        self.data["cameraAudioEnabled"] = Value::Null;
        if let Err(err) = camera.request_audio(enabled).await {
            if matches!(&err, Error::Status(code) if code.is_client_error()) {
                self.data["cameraAudioPending"] = Value::Null;
            }
            return Err(err);
        }
        confirm_audio(enabled, self.refresh_camera_audio_enabled(session).await)
    }

    pub async fn refresh_camera_audio_enabled(
        &mut self,
        session: &Session,
    ) -> Result<Option<bool>> {
        // Keep the last verification time, but never publish the stale reading.
        self.data["cameraAudioEnabled"] = Value::Null;
        let value = self.camera_client(session)?.read_audio().await?;
        if let Some(enabled) = value {
            self.data["cameraAudioEnabled"] = enabled.into();
            self.data["cameraAudioVerifiedAt"] = Utc::now().to_rfc3339().into();
            if self.data["cameraAudioPending"] == enabled {
                self.data["cameraAudioPending"] = Value::Null;
            }
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tokens;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/camera.json")).unwrap()
    }

    #[test]
    fn parses_upstream_camera_fixtures() {
        let source = fixture();
        let session = CameraSession::from_response(source["CAMERA_SESSION_RESPONSE"].clone());
        assert_eq!(session.session_id, "test-session-id-1234");
        assert!(session.session_expiration.is_some());
        assert_eq!(session.turn_servers.len(), 1);
        assert_eq!(session.turn_servers[0]["username"], session.session_id);
        let clip = VideoClip::from_response(source["CAMERA_VIDEOS_RESPONSE"][0].clone());
        assert_eq!(clip.id, "12345");
        assert_eq!(clip.event_type.as_deref(), Some("PET_VISIT"));
        assert!(clip.created_at.is_some());
        let escaped = CameraSession::from_response(
            json!({"signalingURL":format!("{SIGNALING}?version=2"),"sessionToken":"a/+?= &",
                "sessionId":"test","sessionExpiration":4102444800u64}),
        );
        assert_eq!(
            escaped
                .ws_url()
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "accessToken")
                .unwrap()
                .1,
            "a/+?= &"
        );
    }

    async fn fake_camera() -> (Session, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let claims = URL_SAFE_NO_PAD.encode(json!({"exp":4102444800u64,"mid":"test"}).to_string());
        let mut session = Session::new_mock(Some(Tokens {
            access_token: "test-token".into(),
            id_token: format!("e30.{claims}.x"),
            refresh_token: None,
        }))
        .unwrap();
        session.test_origin =
            Some(Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap());
        (session, listener)
    }

    async fn exchange(
        listener: &TcpListener,
        result: &str,
        extra_headers: &str,
        body: &str,
    ) -> String {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut headers = String::new();
        let mut reader = BufReader::new(&mut socket);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            headers.push_str(&line);
        }
        let reply = format!(
            "HTTP/1.1 {result}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
            body.len()
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
        headers
    }

    #[tokio::test]
    async fn paginates_clips_and_never_sends_account_credentials_with_signed_downloads() {
        let (session, listener) = fake_camera().await;
        let server = tokio::spawn(async move {
            for (page, body) in [
                (1, r#"[{"id":1},{"id":"2"}]"#),
                (2, r#"[{"id":2},{"id":"3"}]"#),
                (3, r#"[{"id":3}]"#),
            ] {
                let req = exchange(&listener, "200 OK", "", body).await;
                assert!(req.starts_with(&format!(
                    "GET /prod/v1/cameras/dev/videos?page={page}&timezone=Australia%2FSydney "
                )));
                assert!(req.to_lowercase().contains("authorization: bearer "));
                assert!(req.to_lowercase().contains("x-api-key: test-key"));
            }
            let detail = json!({"hlsUrl":"https://cdn.example/clip.m3u8","chunks":[{"id":12,"downloadUrl":"https://cdn.example/chunk?sig=A%2BB"}]});
            let cookies =
                "Set-Cookie: CloudFront-Policy=value; Secure\r\nSet-Cookie: unrelated=skip\r\n";
            for _ in 0..2 {
                let req = exchange(&listener, "200 OK", cookies, &detail.to_string()).await;
                assert!(req.starts_with("GET /prod/v1/camera-videos/1 "));
            }
            let chunk = exchange(&listener, "200 OK", "", "MP4 data").await;
            assert!(chunk.starts_with("GET /chunk?sig=A%2BB "));
            for private in ["authorization:", "x-api-key:", "cookie:"] {
                assert!(!chunk.to_lowercase().contains(private));
            }
        });
        let mut cam = CameraClient::new(session, "dev", Some("test-key"))
            .with_media_origins(&["https://cdn.example"])
            .unwrap();
        cam.timezone = Some("Australia/Sydney".into());
        let clips = cam
            .get_videos(None, None, None, MAX_VIDEO_PAGES)
            .await
            .unwrap();
        assert_eq!(
            clips.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["1", "2", "3"]
        );
        let playback = cam.get_video_playback("1").await.unwrap().unwrap();
        assert_eq!(playback.cookie_header(), "CloudFront-Policy=value");
        assert_eq!(
            cam.fetch_video_chunks("1").await.unwrap().unwrap(),
            [b"MP4 data".to_vec()]
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn ownership_must_be_affirmative_before_creating_a_session() {
        let (session, listener) = fake_camera().await;
        let cam = CameraClient::new(session, "dev", Some("test-key"));
        let server = tokio::spawn(async move {
            for status in ["302 Found", "403 Forbidden", "204 No Content"] {
                let req = exchange(&listener, status, "", "").await;
                assert!(req.starts_with("POST /prod/v1/auth/validate-token "));
            }
            let mut raw = fixture()["CAMERA_SESSION_RESPONSE"].clone();
            raw["sessionExpiration"] = json!(4102444800u64);
            let req = exchange(&listener, "200 OK", "", &raw.to_string()).await;
            assert!(req.starts_with(
                "GET /api/device-manager/client/generate-session/dev?autoStart=true "
            ));
            assert!(!req.to_lowercase().contains("x-api-key:"));
        });
        assert!(matches!(
            cam.validate_device_ownership().await,
            Err(Error::Status(StatusCode::FOUND))
        ));
        assert!(matches!(
            cam.generate_session(true).await,
            Err(Error::Auth(_))
        ));
        assert!(cam.generate_session(true).await.unwrap().ws_url().is_ok());
        server.await.unwrap();
    }

    #[test]
    fn signaling_requires_trusted_destinations_and_live_credentials() {
        let mut raw = fixture()["CAMERA_SESSION_RESPONSE"].clone();
        raw["sessionExpiration"] = json!(4102444800u64);
        assert!(CameraSession::from_response(raw.clone()).ws_url().is_ok());
        for (key, value) in [
            ("sessionExpiration", json!(0)),
            ("sessionExpiration", Value::Null),
            ("sessionId", json!(" ")),
            ("sessionToken", json!("")),
            (
                "signalingURL",
                json!("ws://watford.ienso-dev.com/api/signaling"),
            ),
            (
                "signalingURL",
                json!("wss://watford.ienso-dev.com.example/api/signaling"),
            ),
            (
                "signalingURL",
                json!("wss://watford.ienso-dev.com:8443/api/signaling"),
            ),
            (
                "signalingURL",
                json!("wss://x@watford.ienso-dev.com/api/signaling"),
            ),
            (
                "signalingURL",
                json!(format!("{SIGNALING}?accessToken=unexpected")),
            ),
            ("turnServer", json!({"urls":["turn:other.example:443"]})),
        ] {
            let mut bad = raw.clone();
            bad[key] = value;
            assert!(CameraSession::from_response(bad).ws_url().is_err(), "{key}");
        }
    }

    #[tokio::test]
    async fn camera_inventory_distinguishes_errors_partial_results_and_empty_lists() {
        let (session, listener) = fake_camera().await;
        let cam = CameraClient::new(session, "dev", None);
        let server = tokio::spawn(async move {
            for (status, body) in [
                ("403 Forbidden", ""),
                ("429 Too Many Requests", ""),
                ("503 Unavailable", ""),
                ("200 OK", "[]"),
                ("200 OK", r#"[{"id":1}]"#),
                ("503 Unavailable", ""),
                ("404 Not Found", ""),
                ("403 Forbidden", ""),
            ] {
                exchange(&listener, status, "", body).await;
            }
        });
        for expected in [403, 429, 503] {
            assert!(
                matches!(cam.get_videos(None,None,None,2).await, Err(Error::Status(code)) if code.as_u16()==expected)
            );
        }
        assert!(
            cam.get_videos(None, None, None, 2)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(cam.get_videos(None,None,None,2).await,
            Err(Error::CameraPartial{loaded:1, source}) if matches!(*source, Error::Status(StatusCode::SERVICE_UNAVAILABLE))));
        assert!(cam.get_video_playback("1").await.unwrap().is_none());
        assert!(matches!(
            cam.get_video_playback("1").await,
            Err(Error::Status(StatusCode::FORBIDDEN))
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn media_destinations_require_explicit_approved_https_origins() {
        let (session, _listener) = fake_camera().await;
        let cam = CameraClient::new(session, "dev", None);
        let details = |url| json!({"chunks":[{"id":1,"downloadUrl":url}]});
        assert!(
            cam.validate_playback(&details("https://cdn.example/clip"))
                .is_err()
        );
        for origin in [
            "http://cdn.example",
            "https://*.example",
            "https://cdn.example/path",
        ] {
            assert!(cam.clone().with_media_origins(&[origin]).is_err());
        }
        let cam = cam.with_media_origins(&["https://cdn.example"]).unwrap();
        for url in [
            "http://cdn.example/clip",
            "https://other.example/clip",
            "https://cdn.example:8443/clip",
            "https://user@cdn.example/clip",
            "https://cdn.example.other/clip",
        ] {
            assert!(cam.validate_playback(&details(url)).is_err());
            assert!(cam.validate_playback(&json!({"hlsUrl":url})).is_err());
        }
        assert!(cam.validate_playback(&json!({"chunks":[{}]})).is_err());
        assert!(
            cam.validate_playback(
                &json!({"chunks": vec![json!({"downloadUrl":"https://cdn.example/clip"});129]})
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn download_is_private_exclusive_and_rolls_back_partial_results() {
        let (session, listener) = fake_camera().await;
        let cam = CameraClient::new(session, "dev", None)
            .with_media_origins(&["https://cdn.example"])
            .unwrap();
        let server = tokio::spawn(async move {
            let detail = json!({"chunks":[{"downloadUrl":"https://cdn.example/part1"},
                {"downloadUrl":"https://cdn.example/part2"}]})
            .to_string();
            for status in ["302 Found", "200 OK"] {
                exchange(&listener, "200 OK", "", &detail).await;
                exchange(&listener, "200 OK", "", "first chunk").await;
                exchange(&listener, status, "", "second chunk").await;
            }
            // On a filename collision, there must be no chunk requests.
            exchange(&listener, "200 OK", "", &detail).await;
        });
        let dir = std::env::temp_dir().join(format!("litterbot-{}", uuid::Uuid::new_v4()));
        assert!(cam.download_video("../clip", &dir).await.is_err());
        assert!(matches!(
            cam.download_video("clip", &dir).await,
            Err(Error::Status(StatusCode::FOUND))
        ));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let paths = cam.download_video("clip", &dir).await.unwrap().unwrap();
        assert_eq!(paths.len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&paths[0]).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(cam.download_video("clip", &dir).await.is_err());
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"first chunk");
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"second chunk");
        std::fs::remove_dir_all(dir).unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn audio_changes_require_confirmation_and_cannot_shadow_newer_reports() {
        let (session, listener) = fake_camera().await;
        let server = tokio::spawn(async move {
            let mut response = fixture()["CAMERA_AUDIO_SETTINGS_RESPONSE"].clone();
            let req = exchange(&listener, "204 No Content", "", "").await;
            assert!(
                req.starts_with("PATCH /prod/v1/cameras/device/desired-settings/audioSettings ")
            );
            let req = exchange(&listener, "200 OK", "", &response.to_string()).await;
            assert!(
                req.starts_with("GET /prod/v1/cameras/device/reported-settings/audioSettings ")
            );
            exchange(&listener, "204 No Content", "", "").await;
            exchange(&listener, "200 OK", "", &response.to_string()).await;
            response["reportedSettings"][0]["data"]["audio_in"]["global"]["mute"] = false.into();
            exchange(&listener, "200 OK", "", &response.to_string()).await;
            exchange(&listener, "503 Service Unavailable", "", "").await;
        });
        let mut robot = Robot::new(
            Family::LitterRobot5,
            json!({"serial":"LR5-S","cameraMetadata":{"deviceId":"device"}}),
        )
        .unwrap();
        assert!(robot.has_camera());
        assert!(robot.set_camera_audio(&session, true).await.is_err());
        assert_eq!(robot.data["cameraAudioEnabled"], false);
        assert_eq!(robot.data["cameraAudioPending"], true);
        assert!(robot.set_camera_audio(&session, false).await.unwrap());
        assert!(robot.data["cameraAudioPending"].is_null());
        assert!(robot.data["cameraAudioVerifiedAt"].is_string());
        robot
            .update(json!({"soundSettings":{"cameraAudioEnabled":true}}))
            .unwrap();
        assert_ne!(robot.status()["camera_audio_enabled"], false);
        assert_eq!(
            robot.refresh_camera_audio_enabled(&session).await.unwrap(),
            Some(true)
        );
        assert_eq!(robot.status()["camera_audio_enabled"], true);
        assert!(robot.refresh_camera_audio_enabled(&session).await.is_err());
        assert!(robot.status()["camera_audio_enabled"].is_null());
        assert!(robot.data["cameraAudioVerifiedAt"].is_string());
        server.await.unwrap();
    }
}
