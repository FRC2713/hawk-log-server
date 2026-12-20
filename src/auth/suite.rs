//! The team sign-in for the two browser pages, `/oauth/authorize` and `/tokens`.
//!
//! The Hawk suite gateway (Caddy with caddy-security) signs people in with Slack
//! and keeps the session in the `AUTHP_ACCESS_TOKEN` cookie, an RSA-signed JWT.
//! Hawk Log Server checks that signature itself with the gateway's public key, along
//! with the issuer, audience, expiry, Slack workspace and the `suite/member` role.
//! A request that reaches the server without passing the gateway therefore can't
//! claim to be anyone, whatever headers it sends.
use crate::core::{Error, Result};
use axum::http::{HeaderMap, header};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;

const COOKIE: &str = "AUTHP_ACCESS_TOKEN";
const AUDIENCE: &str = "hawk-suite";
const MEMBER_ROLE: &str = "suite/member";

/// How to check the suite's signed session.
#[derive(Debug, Clone)]
pub struct SuiteSignIn {
    /// The gateway's issuer, such as `https://apps.example.org/`.
    pub issuer: String,
    /// The Slack workspace ID people must belong to, such as `T01234567`.
    pub team_id: String,
    /// The gateway's RSA public key in PEM form.
    pub public_key_pem: String,
}

/// Someone the gateway signed in.
#[derive(Clone)]
pub(super) struct Person {
    /// Stable identity, `slack:<workspace>:<user>`. Tokens and consents belong to it.
    pub id: String,
    /// Display name, or the identity when the session has none.
    pub name: String,
}

pub(super) struct Verifier {
    key: DecodingKey,
    validation: Validation,
    team_id: String,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    slack_team_id: String,
    slack_user_id: String,
    #[serde(default)]
    roles: Vec<String>,
    name: Option<String>,
}

impl Verifier {
    pub fn new(suite: &SuiteSignIn) -> Result<Self> {
        let key = DecodingKey::from_rsa_pem(suite.public_key_pem.as_bytes()).map_err(|_| {
            Error::new(
                "invalid_arguments",
                "The suite public key must be the gateway's RSA public key in PEM form",
            )
        })?;
        let team = suite.team_id.trim();
        if !(team.starts_with('T')
            && team.len() > 1
            && team
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        {
            return Err(Error::new(
                "invalid_arguments",
                "Give the Slack workspace ID, such as T01234567",
            ));
        }
        if !suite.issuer.starts_with("https://") && !suite.issuer.starts_with("http://") {
            return Err(Error::new(
                "invalid_arguments",
                "Give the suite issuer as an address, such as https://apps.example.org/",
            ));
        }
        let mut validation = Validation::new(Algorithm::RS512);
        validation.algorithms = vec![Algorithm::RS256, Algorithm::RS384, Algorithm::RS512];
        validation.set_issuer(&[suite.issuer.as_str()]);
        validation.set_audience(&[AUDIENCE]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.validate_nbf = true;
        Ok(Self {
            key,
            validation,
            team_id: team.to_owned(),
        })
    }

    /// The signed-in member, or `None` for no session or one that doesn't check out.
    pub fn person(&self, headers: &HeaderMap) -> Option<Person> {
        let token = cookie(headers, COOKIE)?;
        let claims = jsonwebtoken::decode::<Claims>(token, &self.key, &self.validation)
            .ok()?
            .claims;
        let member = claims.slack_team_id == self.team_id
            && !claims.slack_user_id.is_empty()
            && claims.sub == format!("slack:{}:{}", self.team_id, claims.slack_user_id)
            && claims.roles.iter().any(|role| role == MEMBER_ROLE);
        member.then(|| Person {
            name: claims
                .name
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
                .unwrap_or_else(|| claims.sub.clone()),
            id: claims.sub,
        })
    }
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.trim_matches('"'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header};
    use serde_json::{Value, json};

    const SIGNING_KEY: &[u8] = include_bytes!("../../tests/fixtures/suite/signing-key.pem");
    const OTHER_KEY: &[u8] = include_bytes!("../../tests/fixtures/suite/other-key.pem");
    const PUBLIC_KEY: &str = include_str!("../../tests/fixtures/suite/public-key.pem");

    fn verifier() -> Verifier {
        Verifier::new(&SuiteSignIn {
            issuer: "https://apps.suite.test/".into(),
            team_id: "TTEST".into(),
            public_key_pem: PUBLIC_KEY.into(),
        })
        .unwrap()
    }

    fn claims() -> Value {
        let now = jsonwebtoken::get_current_timestamp();
        json!({
            "sub": "slack:TTEST:UADA", "slack_team_id": "TTEST", "slack_user_id": "UADA",
            "iss": "https://apps.suite.test/", "aud": "hawk-suite",
            "roles": ["authp/user", "suite/member"], "name": "Ada",
            "iat": now, "nbf": now - 60, "exp": now + 3600,
        })
    }

    fn with(changes: Value) -> Value {
        let mut claims = claims();
        for (key, value) in changes.as_object().unwrap() {
            if value.is_null() {
                claims.as_object_mut().unwrap().remove(key);
            } else {
                claims[key] = value.clone();
            }
        }
        claims
    }

    fn headers(cookie: String) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        headers
    }

    fn signed(claims: &Value, key: &[u8]) -> HeaderMap {
        let token = jsonwebtoken::encode(
            &Header::new(Algorithm::RS512),
            claims,
            &EncodingKey::from_rsa_pem(key).unwrap(),
        )
        .unwrap();
        headers(format!("a=b; AUTHP_ACCESS_TOKEN={token}"))
    }

    #[test]
    fn a_gateway_session_names_the_member() {
        let person = verifier().person(&signed(&claims(), SIGNING_KEY)).unwrap();
        assert_eq!(
            (person.id.as_str(), person.name.as_str()),
            ("slack:TTEST:UADA", "Ada")
        );
        let unnamed = verifier()
            .person(&signed(&with(json!({"name": null})), SIGNING_KEY))
            .unwrap();
        assert_eq!(unnamed.name, "slack:TTEST:UADA");
    }

    #[test]
    fn sessions_that_do_not_check_out_name_no_one() {
        let now = jsonwebtoken::get_current_timestamp();
        let refused = [
            ("another key", signed(&claims(), OTHER_KEY)),
            (
                "expired",
                signed(&with(json!({"exp": now - 300})), SIGNING_KEY),
            ),
            (
                "not yet valid",
                signed(&with(json!({"nbf": now + 300})), SIGNING_KEY),
            ),
            (
                "another issuer",
                signed(&with(json!({"iss": "https://other.test/"})), SIGNING_KEY),
            ),
            (
                "another audience",
                signed(&with(json!({"aud": "other"})), SIGNING_KEY),
            ),
            (
                "no audience",
                signed(&with(json!({"aud": null})), SIGNING_KEY),
            ),
            (
                "another workspace",
                signed(
                    &with(json!({"slack_team_id": "TOTHER", "sub": "slack:TOTHER:UADA"})),
                    SIGNING_KEY,
                ),
            ),
            (
                "subject for someone else",
                signed(&with(json!({"sub": "slack:TTEST:UEVE"})), SIGNING_KEY),
            ),
            (
                "not a member",
                signed(&with(json!({"roles": ["authp/user"]})), SIGNING_KEY),
            ),
            ("no session", headers("theme=dark".into())),
            (
                "unsigned",
                headers({
                    let token = jsonwebtoken::encode(
                        &Header::new(Algorithm::RS512),
                        &claims(),
                        &EncodingKey::from_rsa_pem(SIGNING_KEY).unwrap(),
                    )
                    .unwrap();
                    let mut parts: Vec<&str> = token.split('.').collect();
                    parts[2] = "";
                    format!("AUTHP_ACCESS_TOKEN={}", parts.join("."))
                }),
            ),
            // HMAC keyed with the public key must not pass for an RSA signature.
            (
                "public key as HMAC secret",
                headers(format!(
                    "AUTHP_ACCESS_TOKEN={}",
                    jsonwebtoken::encode(
                        &Header::new(Algorithm::HS256),
                        &claims(),
                        &EncodingKey::from_secret(PUBLIC_KEY.as_bytes())
                    )
                    .unwrap()
                )),
            ),
        ];
        for (case, headers) in refused {
            assert!(verifier().person(&headers).is_none(), "{case}");
        }
    }

    #[test]
    fn setup_mistakes_are_explained() {
        let suite = |issuer: &str, team: &str, key: &str| SuiteSignIn {
            issuer: issuer.into(),
            team_id: team.into(),
            public_key_pem: key.into(),
        };
        for bad in [
            suite("https://apps.suite.test/", "TTEST", "not a key"),
            suite("https://apps.suite.test/", "workspace", PUBLIC_KEY),
            suite("apps.suite.test", "TTEST", PUBLIC_KEY),
        ] {
            assert_eq!(Verifier::new(&bad).err().unwrap().code, "invalid_arguments");
        }
    }
}
