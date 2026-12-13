//! Only saved ID tokens cross a caller-controlled trust boundary. Cognito responses
//! arrive directly from the fixed HTTPS endpoint on our no-redirect client.
use super::{CLIENT_ID, COGNITO, POOL, Session, read_body};
use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    token_use: String,
    mid: String,
    exp: i64,
    nbf: Option<i64>,
}

#[derive(Deserialize)]
struct KeySet {
    keys: Vec<Key>,
}

#[derive(Deserialize)]
struct Key {
    kid: String,
    alg: String,
    kty: String,
    r#use: String,
    n: String,
    e: String,
}

fn invalid() -> Error {
    Error::Auth("Invalid saved Cognito identity. Sign in again.".into())
}

fn decode(value: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid())
}

struct SignedToken<'a> {
    message: &'a str,
    signature: Vec<u8>,
    kid: String,
    payload: &'a str,
}

impl<'a> SignedToken<'a> {
    fn parse(token: &'a str) -> Result<Self> {
        if token.len() > 64 * 1024 {
            return Err(invalid());
        }
        let (message, signature) = token.rsplit_once('.').ok_or_else(invalid)?;
        let (header, payload) = message.split_once('.').ok_or_else(invalid)?;
        let header: Header = serde_json::from_slice(&decode(header)?).map_err(|_| invalid())?;
        if header.alg != "RS256"
            || header.kid.is_empty()
            || payload.is_empty()
            || payload.contains('.')
            || signature.is_empty()
        {
            return Err(invalid());
        }
        Ok(Self {
            message,
            signature: decode(signature)?,
            kid: header.kid,
            payload,
        })
    }

    fn verify(&self, keys: &KeySet, now: i64) -> Result<()> {
        let key = keys
            .keys
            .iter()
            .find(|key| {
                key.kid == self.kid && key.kty == "RSA" && key.alg == "RS256" && key.r#use == "sig"
            })
            .ok_or_else(invalid)?;
        RsaPublicKeyComponents {
            n: decode(&key.n)?,
            e: decode(&key.e)?,
        }
        .verify(
            &RSA_PKCS1_2048_8192_SHA256,
            self.message.as_bytes(),
            &self.signature,
        )
        .map_err(|_| invalid())?;
        let claims: Claims =
            serde_json::from_slice(&decode(self.payload)?).map_err(|_| invalid())?;
        claims.validate(now)
    }
}

impl Claims {
    fn validate(&self, now: i64) -> Result<()> {
        if self.iss != format!("{COGNITO}{POOL}")
            || self.aud != CLIENT_ID
            || self.token_use != "id"
            || self.mid.trim().is_empty()
            || self.exp <= now
            || self.nbf.is_some_and(|n| n > now)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Session {
    pub(super) async fn verify_import(&self, token: &str) -> Result<()> {
        let jwt = SignedToken::parse(token)?;
        // Never follow a key URL from a JWT. Verification runs once per import,
        // so a new session automatically observes key rotation.
        let url = self.route(&format!("{COGNITO}{POOL}/.well-known/jwks.json"))?;
        let response = self.http.get(url).send().await?;
        if !response.status().is_success() {
            return Err(Error::Status(response.status()));
        }
        let keys = serde_json::from_slice(&read_body(response).await?).map_err(|_| invalid())?;
        jwt.verify(&keys, chrono::Utc::now().timestamp())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_wrong_issuer_client_use_or_time() {
        let valid = || Claims {
            iss: format!("{COGNITO}{POOL}"),
            aud: CLIENT_ID.into(),
            token_use: "id".into(),
            mid: "example".into(),
            exp: 101,
            nbf: None,
        };
        valid().validate(100).unwrap();
        for bad in [
            Claims {
                iss: "other".into(),
                ..valid()
            },
            Claims {
                aud: "other".into(),
                ..valid()
            },
            Claims {
                token_use: "access".into(),
                ..valid()
            },
            Claims {
                mid: String::new(),
                ..valid()
            },
            Claims {
                exp: 100,
                ..valid()
            },
            Claims {
                nbf: Some(110),
                ..valid()
            },
        ] {
            assert!(bad.validate(100).is_err());
        }
    }
}
