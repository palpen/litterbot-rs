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
        let payload = self.id_token.split('.').nth(1)?;
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?).ok()
    }

    // These claims schedule refresh and identify the account. The service authorizes requests.
    pub fn is_valid(&self) -> bool {
        self.claims()
            .and_then(|v| v["exp"].as_i64())
            .is_some_and(|exp| exp > Utc::now().timestamp() + 30)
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

/// Clones share the connection pool, tokens and a per-account refresh lock.
#[derive(Clone)]
pub struct Session {
    http: Client,
    tokens: Arc<watch::Sender<Option<Tokens>>>,
    refresh_lock: Arc<Mutex<()>>,
    #[cfg(test)]
    pub(crate) test_origin: Option<Url>,
}

impl Session {
    pub fn new(tokens: Option<Tokens>) -> Result<Self> {
        let http = Client::builder()
            .user_agent(concat!("litterbot/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self::with_client(http, tokens))
    }

    /// Reuse an application-owned client, including its proxy, TLS and timeout configuration.
    pub fn with_client(http: Client, tokens: Option<Tokens>) -> Self {
        Self {
            http,
            tokens: Arc::new(watch::channel(tokens).0),
            refresh_lock: Arc::default(),
            #[cfg(test)]
            test_origin: None,
        }
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    /// Observe refreshed tokens for persistence in an application-owned secret store.
    pub fn subscribe_tokens(&self) -> watch::Receiver<Option<Tokens>> {
        self.tokens.subscribe()
    }

    pub fn tokens(&self) -> Option<Tokens> {
        self.tokens.borrow().clone()
    }

    pub fn user_id(&self) -> Result<String> {
        self.tokens()
            .and_then(|t| t.claims())
            .and_then(|v| v["mid"].as_str().map(String::from))
            .ok_or_else(|| Error::Auth("ID token contains no account ID (mid)".into()))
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
            let body: Value = response.json().await.unwrap_or_default();
            return Err(Error::Auth(format!(
                "{status} ({})",
                body["__type"].as_str().unwrap_or("Cognito request failed")
            )));
        }
        Ok(response.json().await?)
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<()> {
        let _guard = self.refresh_lock.lock().await;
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
            return Err(Error::Auth(format!(
                "Unexpected Cognito challenge {}",
                challenge["ChallengeName"]
            )));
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
        if let Some(next) = result["ChallengeName"].as_str() {
            return Err(Error::Auth(format!(
                "Additional Cognito challenge required ({next})"
            )));
        }
        self.tokens.send_replace(Some(Tokens::from_response(
            &result["AuthenticationResult"],
            None,
        )?));
        Ok(())
    }

    pub async fn id_token(&self) -> Result<String> {
        if let Some(t) = self.tokens().filter(Tokens::is_valid) {
            return Ok(t.id_token);
        }
        let _guard = self.refresh_lock.lock().await;
        if let Some(t) = self.tokens().filter(Tokens::is_valid) {
            return Ok(t.id_token);
        }
        let refresh = self
            .tokens()
            .and_then(|t| t.refresh_token)
            .ok_or_else(|| Error::Auth("Sign in or provide a refresh token".into()))?;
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
        let id = tokens.id_token.clone();
        self.tokens.send_replace(Some(tokens));
        Ok(id)
    }

    /// Send an authenticated JSON request to a trusted Whisker endpoint.
    pub async fn request(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
    ) -> Result<Value> {
        let method = Method::from_bytes(method.as_bytes())
            .map_err(|_| Error::Invalid("Invalid HTTP method".into()))?;
        let dest = self.route(url)?;
        let mut req = self
            .http
            .request(method, dest)
            .bearer_auth(self.id_token().await?);
        if url.starts_with(&format!("{V2}/"))
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("x-api-key"))
        {
            req = req.header("x-api-key", API_KEY);
        }
        for &(key, val) in headers {
            req = req.header(key, val);
        }
        if let Some(v) = body {
            req = req.json(v);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status.as_u16() == 500 {
            let v: Value = resp.json().await.unwrap_or_default();
            return Err(Error::Invalid(
                v.get("developerMessage")
                    .and_then(Value::as_str)
                    .unwrap_or("Server rejected the request")
                    .to_string(),
            ));
        }
        if status.is_redirection() {
            return Err(Error::Protocol(format!(
                "Unexpected HTTP redirect {status}"
            )));
        }
        let bytes = resp.error_for_status()?.bytes().await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        let data: Value = serde_json::from_slice(&bytes)?;
        if let Some(e) = data["errors"].as_array().and_then(|e| e.first()) {
            return Err(Error::Protocol(
                e["message"]
                    .as_str()
                    .unwrap_or("GraphQL request failed")
                    .into(),
            ));
        }
        Ok(data)
    }
}
