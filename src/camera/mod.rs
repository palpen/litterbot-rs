//! Litter-Robot 5 Pro camera inventory, recordings and WebRTC signaling.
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
use std::path::{Path, PathBuf};
use url::Url;

const WATFORD_API: &str = "https://watford.ienso-dev.com";
const SETTINGS_API: &str = "https://7mnuil943l.execute-api.us-east-1.amazonaws.com/prod/v1";
const INVENTORY_API: &str = "https://rrntg65uwf.execute-api.us-east-1.amazonaws.com/prod/v1";
const FRONT: &str = "sensor_0_1080p";
const GLOBE: &str = "sensor_1_720p";
pub const MAX_VIDEO_PAGES: usize = 50;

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

/// The camera's session token and TURN credentials are short-lived.
#[derive(Clone)]
pub struct CameraSession {
    pub session_id: String,
    pub session_token: String,
    pub session_expiration: Option<DateTime<Utc>>,
    pub signaling_url: String,
    pub turn_servers: Vec<Value>,
    pub raw: Value,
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
            signaling_url: string(&raw, "signalingURL")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "wss://watford.ienso-dev.com/api/signaling".into()),
            turn_servers,
            raw,
        }
    }

    pub fn ws_url(&self) -> Result<Url> {
        let mut url = Url::parse(&self.signaling_url)
            .map_err(|_| Error::Protocol("Invalid signaling URL".into()))?;
        if !matches!(url.scheme(), "ws" | "wss") {
            return Err(Error::Protocol("Expected a WebSocket signaling URL".into()));
        }
        url.query_pairs_mut()
            .append_pair("accessToken", &self.session_token);
        Ok(url)
    }

    pub fn is_expired(&self) -> bool {
        self.session_expiration
            .is_some_and(|time| Utc::now() >= time)
    }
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
        let mut builder = self
            .session
            .http()
            .request(method, self.session.route(url.as_str())?)
            .bearer_auth(self.session.id_token().await?);
        if settings_auth && let Some(key) = &self.api_key {
            builder = builder.header("x-api-key", key);
        }
        if let Some(value) = body {
            builder = builder.json(value);
        }
        builder.send().await.map_err(http_error)
    }

    async fn get(&self, url: Url) -> Result<Option<Value>> {
        let resp = self.request(Method::GET, url, None, true).await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        resp.json().await.map(Some).map_err(http_error)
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
        let raw: Value = self
            .request(Method::GET, url, None, false)
            .await?
            .error_for_status()
            .map_err(http_error)?
            .json()
            .await
            .map_err(http_error)?;
        if !raw.is_object() {
            return Err(Error::Protocol("Unexpected camera session response".into()));
        }
        Ok(CameraSession::from_response(raw))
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
        resp.error_for_status().map_err(http_error)?;
        Ok(true)
    }

    pub async fn get_settings(&self, settings_type: &str) -> Result<Option<Value>> {
        let url = self.device_url(SETTINGS_API, &["reported-settings", settings_type])?;
        let data = self.get(url).await?.unwrap_or_default();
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
        Ok(self
            .request(Method::PATCH, url, Some(&payload), true)
            .await?
            .status()
            .is_success())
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

    pub async fn set_audio_enabled(&self, enabled: bool) -> Result<bool> {
        self.patch_settings(
            "audioSettings",
            json!({"audio_in":{"global":{"mute":!enabled}}}),
        )
        .await
    }

    pub async fn get_camera_info(&self) -> Result<Option<Value>> {
        Ok(self
            .get(self.device_url(INVENTORY_API, &[])?)
            .await?
            .filter(Value::is_object))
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
        let value = self.get(url).await?.unwrap_or_default();
        Ok(value
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
            .take(limit.unwrap_or(usize::MAX))
            .cloned()
            .collect())
    }

    /// Returns clips in service order. A later failed page yields the clips already loaded.
    pub async fn get_videos(
        &self,
        date: Option<NaiveDate>,
        limit: Option<usize>,
        timezone: Option<&str>,
        max_pages: usize,
    ) -> Result<Vec<VideoClip>> {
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
            let items = match self.get(url.clone()).await {
                Ok(Some(Value::Array(items))) => items,
                Err(err) if page == 1 => return Err(err),
                _ => break,
            };
            let previous = clips.len();
            for item in items.into_iter().filter(Value::is_object) {
                let clip = VideoClip::from_response(item);
                if seen.insert(clip.id.clone()) {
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
        if !resp.status().is_success() {
            return Ok(None);
        }
        let cookies = resp
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|header| header.to_str().ok()?.split(';').next()?.split_once('='))
            .filter(|(key, _)| key.starts_with("CloudFront-"))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let raw: Value = resp.json().await.map_err(http_error)?;
        Ok(raw.is_object().then(|| VideoPlayback {
            clip_id: clip_id.into(),
            hls_url: string(&raw, "hlsUrl"),
            cookies,
            raw,
        }))
    }

    pub async fn fetch_video_chunks(&self, clip_id: &str) -> Result<Option<Vec<Vec<u8>>>> {
        let Some(playback) = self.get_video_playback(clip_id).await? else {
            return Ok(None);
        };
        let mut chunks = Vec::new();
        for chunk in playback.chunks() {
            // The CDN signs the URL. Account and inventory credentials belong only on the detail request.
            let bytes = self
                .session
                .http()
                .get(chunk.download_url)
                .send()
                .await
                .map_err(http_error)?
                .error_for_status()
                .map_err(http_error)?
                .bytes()
                .await
                .map_err(http_error)?;
            chunks.push(bytes.to_vec());
        }
        Ok(Some(chunks))
    }

    /// Writes separate MP4 chunks because a clip can switch resolution between cameras.
    pub async fn download_video(
        &self,
        clip_id: &str,
        directory: &Path,
    ) -> Result<Option<Vec<PathBuf>>> {
        if clip_id.contains(['/', '\\'])
            || Path::new(clip_id).file_name().and_then(|s| s.to_str()) != Some(clip_id)
        {
            return Err(Error::Invalid("Clip ID must be a file name".into()));
        }
        let Some(chunks) = self.fetch_video_chunks(clip_id).await? else {
            return Ok(None);
        };
        let mut paths = Vec::new();
        if !chunks.is_empty() {
            tokio::fs::create_dir_all(directory)
                .await
                .map_err(|e| Error::Invalid(e.to_string()))?;
        }
        for (i, chunk) in chunks.into_iter().enumerate() {
            let path = directory.join(format!("{clip_id}_{i:02}.mp4"));
            tokio::fs::write(&path, chunk)
                .await
                .map_err(|e| Error::Invalid(e.to_string()))?;
            paths.push(path);
        }
        Ok(Some(paths))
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

    pub async fn set_camera_audio(&mut self, session: &Session, enabled: bool) -> Result<bool> {
        let changed = self
            .camera_client(session)?
            .set_audio_enabled(enabled)
            .await?;
        if changed {
            self.data["cameraAudioEnabled"] = enabled.into();
        }
        Ok(changed)
    }

    pub async fn refresh_camera_audio_enabled(
        &mut self,
        session: &Session,
    ) -> Result<Option<bool>> {
        let value = self
            .camera_client(session)?
            .get_audio_settings()
            .await?
            .and_then(|settings| settings["audio_in"]["global"]["mute"].as_bool())
            .map(|mute| !mute);
        if let Some(enabled) = value {
            self.data["cameraAudioEnabled"] = enabled.into();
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
            json!({"signalingURL":"wss://example.org/stream?version=2","sessionToken":"a/+?= &"}),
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
        let mut session = Session::new(Some(Tokens {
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
        let addr = listener.local_addr().unwrap();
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
            let detail = json!({"hlsUrl":"https://cdn.example/clip.m3u8","chunks":[{"id":12,"downloadUrl":format!("http://{addr}/chunk?sig=A%2BB")}]});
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
        let mut cam = CameraClient::new(session, "dev", Some("test-key"));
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
    async fn audio_cache_tracks_successful_changes_and_reported_settings() {
        let (session, listener) = fake_camera().await;
        let server = tokio::spawn(async move {
            let response = fixture()["CAMERA_AUDIO_SETTINGS_RESPONSE"].to_string();
            let req = exchange(&listener, "204 No Content", "", "").await;
            assert!(
                req.starts_with("PATCH /prod/v1/cameras/device/desired-settings/audioSettings ")
            );
            let req = exchange(&listener, "200 OK", "", &response).await;
            assert!(
                req.starts_with("GET /prod/v1/cameras/device/reported-settings/audioSettings ")
            );
        });
        let mut robot = Robot::new(
            Family::LitterRobot5,
            json!({"serial":"LR5-S","cameraMetadata":{"deviceId":"device"}}),
        )
        .unwrap();
        assert!(robot.has_camera());
        assert!(robot.set_camera_audio(&session, true).await.unwrap());
        assert_eq!(robot.data["cameraAudioEnabled"], true);
        assert_eq!(
            robot.refresh_camera_audio_enabled(&session).await.unwrap(),
            Some(false)
        );
        assert_eq!(robot.data["cameraAudioEnabled"], false);
        server.await.unwrap();
    }
}
