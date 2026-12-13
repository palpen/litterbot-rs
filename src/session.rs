mod verify;
use std::{fmt, sync::Arc, time::Duration};

use aws_cognito_srp::{SrpClient, User};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, watch};

use crate::{API_KEY, Error, Result};

const COGNITO: &str = "https://cognito-idp.us-east-1.amazonaws.com/";
const POOL: &str = "us-east-1_rjhNnZVAm";
const CLIENT_ID: &str = "4552ujeu3aic90nf8qn53levmn";
pub(crate) const V2: &str = "https://v2.api.whisker.iothings.site";

/// Compatible with a token dictionary saved by pylitterbot.
#[derive(Clone, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub id_token: String,
    pub refresh_token: Option<String>,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Tokens([redacted])")
    }
}

impl Tokens {
    fn claims(&self) -> Option<Value> {
        if self.id_token.len() > 64 * 1024 {
            return None;
        }
        let payload = self.id_token.split('.').nth(1)?;
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?).ok()
    }

    /// Expiry hint only. This does not authenticate an imported identity.
    pub fn expires_later_than_refresh_window(&self) -> bool {
        self.claims()
            .and_then(|v| v["exp"].as_i64())
            .is_some_and(|exp| exp > Utc::now().timestamp() + 30)
    }

    #[deprecated(
        note = "Expiry is not validity. Use expires_later_than_refresh_window for scheduling."
    )]
    pub fn is_valid(&self) -> bool {
        self.expires_later_than_refresh_window()
    }

    fn from_response(data: &Value, prior_refresh: Option<String>) -> Result<Self> {
        Ok(Self {
            access_token: field(data, "AccessToken")?.into(),
            id_token: field(data, "IdToken")?.into(),
            refresh_token: data["RefreshToken"]
                .as_str()
                .map(String::from)
                .or(prior_refresh),
        })
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Protocol(format!("Missing Cognito field {key}")))
}

const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn ws_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_frame_size(Some(2 * 1024 * 1024))
        .max_message_size(Some(2 * 1024 * 1024))
}

pub(crate) async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let too_big = || Error::Protocol("JSON response exceeds 8 MiB".into());
    if response
        .content_length()
        .is_some_and(|n| n > MAX_JSON_BYTES as u64)
    {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_JSON_BYTES - bytes.len() {
            return Err(too_big());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn api_key_value(key: &str) -> Result<reqwest::header::HeaderValue> {
    let mut header = reqwest::header::HeaderValue::from_str(key)
        .map_err(|_| Error::Invalid("Invalid service key".into()))?;
    header.set_sensitive(true);
    Ok(header)
}

fn service_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| Error::Invalid("Malformed service URL".into()))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
        || !matches!(
            url.host_str(),
            Some(
                "v2.api.whisker.iothings.site"
                    | "lr4.iothings.site"
                    | "ub.prod.iothings.site"
                    | "cognito.hasura.iothings.site"
                    | "pet-profile.iothings.site"
                    | "42nk7qrhdg.execute-api.us-east-1.amazonaws.com"
            )
        )
    {
        return Err(Error::Invalid("Untrusted service origin".into()));
    }
    Ok(url)
}

/// Clones share the connection pool, authenticated tokens and a refresh lock.
/// A session is bound to one account. Create a new one to switch accounts.
#[derive(Clone)]
pub struct Session {
    http: Client,
    tokens: Arc<watch::Sender<Option<Tokens>>>,
    // Imported credentials stay private until their identity has been verified.
    refresh_lock: Arc<Mutex<Option<Tokens>>>,
    #[cfg(test)]
    pub(crate) test_origin: Option<Url>,
}

impl Session {
    /// When given saved tokens, call id_token().await before using synchronous
    /// account getters. Account::from_tokens does this automatically.
    pub fn new(tokens: Option<Tokens>) -> Result<Self> {
        let http = Client::builder()
            .user_agent(concat!("litterbot/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            http,
            tokens: Arc::new(watch::channel(None).0),
            refresh_lock: Arc::new(Mutex::new(tokens)),
            #[cfg(test)]
            test_origin: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_mock(tokens: Option<Tokens>) -> Result<Self> {
        let session = Self::new(None)?;
        session.tokens.send_replace(tokens);
        Ok(session)
    }

    pub(crate) fn http(&self) -> &Client {
        &self.http
    }

    /// Observe authenticated credentials for persistence to an application-owned secret store.
    pub fn subscribe_tokens(&self) -> watch::Receiver<Option<Tokens>> {
        self.tokens.subscribe()
    }

    pub fn tokens(&self) -> Option<Tokens> {
        self.tokens.borrow().clone()
    }

    pub fn user_id(&self) -> Result<String> {
        self.tokens()
            .and_then(|t| t.claims())
            .and_then(|v| {
                v["mid"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
            })
            .ok_or_else(|| Error::Auth("No verified account identity. Sign in again.".into()))
    }

    pub(crate) fn route(&self, url: &str) -> Result<Url> {
        let url = Url::parse(url).map_err(|_| Error::Invalid("Malformed endpoint URL".into()))?;
        #[cfg(test)]
        if let Some(base) = self.test_origin.as_ref() {
            let mut routed = base.clone();
            routed.set_path(url.path());
            routed.set_query(url.query());
            return Ok(routed);
        }
        Ok(url)
    }

    async fn cognito(&self, action: &str, payload: Value) -> Result<Value> {
        let response = self
            .http
            .post(self.route(COGNITO)?)
            .header(
                "x-amz-target",
                format!("AWSCognitoIdentityProviderService.{action}"),
            )
            .header("content-type", "application/x-amz-json-1.1")
            .json(&payload)
            .send()
            .await?;
        if !response.status().is_success() {
            let status = response.status();
            return Err(Error::Auth(format!(
                "Cognito returned {status}. Sign in again."
            )));
        }
        Ok(serde_json::from_slice(&read_body(response).await?)?)
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<()> {
        let mut pending = self.refresh_lock.lock().await;
        if self.tokens().is_some() {
            return Err(Error::Auth(
                "Create a new session to change accounts".into(),
            ));
        }
        // SRP modular exponentiation is CPU-bound. Keep it off Tokio's I/O workers.
        let user = User::new(POOL, username, password);
        let (client, params) = tokio::task::spawn_blocking(move || {
            let client = SrpClient::new(user, CLIENT_ID, None);
            let params = client.get_auth_parameters();
            (client, params)
        })
        .await
        .map_err(|_| Error::Auth("SRP initialization failed".into()))?;
        let challenge = self
            .cognito(
                "InitiateAuth",
                json!({
                    "AuthFlow":"USER_SRP_AUTH","ClientId":CLIENT_ID,
                    "AuthParameters":{"USERNAME":params.username,"SRP_A":params.a}
                }),
            )
            .await?;
        if challenge["ChallengeName"] != "PASSWORD_VERIFIER" {
            return Err(Error::Auth(
                "Unexpected Cognito challenge. Sign in again.".into(),
            ));
        }
        let challenge_session = challenge["Session"].as_str().map(String::from);
        let (canonical_user, response) = tokio::task::spawn_blocking(move || {
            let params = &challenge["ChallengeParameters"];
            let username = field(params, "USER_ID_FOR_SRP")?;
            let response = client
                .verify(
                    field(params, "SECRET_BLOCK")?,
                    username,
                    field(params, "SALT")?,
                    field(params, "SRP_B")?,
                )
                .map_err(|_| Error::Auth("Invalid SRP challenge".into()))?;
            Ok::<_, Error>((username.to_owned(), response))
        })
        .await
        .map_err(|_| Error::Auth("SRP verification failed".into()))??;
        let mut answer = json!({
            "ClientId":CLIENT_ID,"ChallengeName":"PASSWORD_VERIFIER",
            "ChallengeResponses":{
                "USERNAME":canonical_user,"PASSWORD_CLAIM_SECRET_BLOCK":response.password_claim_secret_block,
                "PASSWORD_CLAIM_SIGNATURE":response.password_claim_signature,"TIMESTAMP":response.timestamp
            }
        });
        if let Some(s) = challenge_session {
            answer["Session"] = json!(s);
        }
        let result = self.cognito("RespondToAuthChallenge", answer).await?;
        if result["ChallengeName"].is_string() {
            return Err(Error::Auth(
                "Additional Cognito challenge required. Complete sign-in outside this session."
                    .into(),
            ));
        }
        let tokens = Tokens::from_response(&result["AuthenticationResult"], None)?;
        self.install(tokens)?;
        *pending = None;
        Ok(())
    }

    fn install(&self, tokens: Tokens) -> Result<String> {
        let claims = tokens
            .claims()
            .ok_or_else(|| Error::Auth("Malformed ID token".into()))?;
        let id = field(&claims, "mid")?;
        if !tokens.expires_later_than_refresh_window()
            || id.trim().is_empty()
            || (self.tokens().is_some() && self.user_id()? != id)
        {
            return Err(Error::Auth(
                "Expired or mismatched account identity. Sign in again.".into(),
            ));
        }
        let result = tokens.id_token.clone();
        self.tokens.send_replace(Some(tokens));
        Ok(result)
    }

    pub async fn id_token(&self) -> Result<String> {
        if let Some(tokens) = self
            .tokens()
            .filter(Tokens::expires_later_than_refresh_window)
        {
            return Ok(tokens.id_token);
        }
        self.obtain_token(None).await
    }

    pub(crate) async fn refresh_after_unauthorized(&self, rejected: &str) -> Result<String> {
        self.obtain_token(Some(rejected)).await
    }

    async fn obtain_token(&self, rejected: Option<&str>) -> Result<String> {
        let mut pending = self.refresh_lock.lock().await;
        let current = self.tokens();
        if let Some(t) = &current
            && t.expires_later_than_refresh_window()
            && rejected != Some(t.id_token.as_str())
        {
            return Ok(t.id_token.clone());
        }
        if let Some(saved) = pending
            .as_ref()
            .filter(|t| t.expires_later_than_refresh_window())
        {
            self.verify_import(&saved.id_token).await?;
            let token = self.install(saved.clone())?;
            *pending = None;
            return Ok(token);
        }
        // An expired import contributes only the refresh grant. No identifier,
        // URL, access token or other claim from it is trusted.
        let refresh = current
            .as_ref()
            .or(pending.as_ref())
            .and_then(|t| t.refresh_token.as_deref())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Auth("Sign in again or provide a refresh token".into()))?
            .to_owned();
        let result = self
            .cognito(
                "InitiateAuth",
                json!({
                    "AuthFlow":"REFRESH_TOKEN_AUTH","ClientId":CLIENT_ID,
                    "AuthParameters":{"REFRESH_TOKEN":refresh}
                }),
            )
            .await?;
        let tokens = Tokens::from_response(&result["AuthenticationResult"], Some(refresh))?;
        let id = self.install(tokens)?;
        *pending = None;
        Ok(id)
    }

    /// Only internal device routes can use this capability. Camera and Cognito
    /// credentials are handled by their own fixed-origin request builders.
    pub(crate) async fn request(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
    ) -> Result<Value> {
        let method = Method::from_bytes(method.as_bytes())
            .map_err(|_| Error::Invalid("Invalid HTTP method".into()))?;
        let endpoint = service_url(url)?;
        let dest = self.route(endpoint.as_str())?;
        let safe = method == Method::GET
            || (method == Method::POST
                && matches!(
                    endpoint.host_str(),
                    Some(
                        "lr4.iothings.site"
                            | "cognito.hasura.iothings.site"
                            | "pet-profile.iothings.site"
                    )
                )
                && body
                    .and_then(|v| v["query"].as_str())
                    .is_some_and(|q| q.trim_start().starts_with("query ")));
        let build = |token: &str| -> Result<reqwest::RequestBuilder> {
            let mut req = self
                .http
                .request(method.clone(), dest.clone())
                .bearer_auth(token);
            if endpoint.origin() == Url::parse(V2).expect("static URL").origin() {
                req = req.header("x-api-key", api_key_value(API_KEY)?);
            }
            for &(key, value) in headers {
                if !key.eq_ignore_ascii_case("x-api-key")
                    || endpoint.host_str() != Some("42nk7qrhdg.execute-api.us-east-1.amazonaws.com")
                {
                    return Err(Error::Invalid("Unexpected service header".into()));
                }
                req = req.header(key, api_key_value(value)?);
            }
            if let Some(v) = body {
                req = req.json(v);
            }
            Ok(req)
        };
        let token = self.id_token().await?;
        let mut response = build(&token)?.send().await?;
        if safe && response.status() == reqwest::StatusCode::UNAUTHORIZED {
            drop(response);
            let token = self.refresh_after_unauthorized(&token).await?;
            response = build(&token)?.send().await?;
        }
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Error::Auth("Authorization rejected. Sign in again.".into()));
        }
        if !status.is_success() {
            return Err(Error::Status(status));
        }
        let bytes = read_body(response).await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        let data: Value = serde_json::from_slice(&bytes)?;
        if data
            .get("errors")
            .is_some_and(|e| !e.is_null() && e.as_array().is_none_or(|list| !list.is_empty()))
        {
            return Err(Error::Protocol("GraphQL operation failed".into()));
        }
        // Some command services encode a rejection in an otherwise successful
        // HTTP response. Never turn that into an affirmative acknowledgement.
        if !safe
            && (data == false
                || data["success"] == false
                || data
                    .get("error")
                    .is_some_and(|v| !v.is_null() && v != false && v != ""))
        {
            return Err(Error::Protocol("Command was not acknowledged".into()));
        }
        Ok(data)
    }
}
