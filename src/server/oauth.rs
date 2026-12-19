//! OAuth 2.1 for MCP clients such as claude.ai, and the personal token page.
//!
//! The Hawk suite gateway (Caddy with caddy-security) signs people in with Slack.
//! It should guard exactly two paths, `/oauth/authorize` and `/tokens`, so people
//! without a session are sent to sign in; Hawk Scope then checks the signed
//! session itself on those two pages ([`super::suite`]). Every other route here is
//! public by design (discovery metadata, client registration, the token endpoint),
//! and `/mcp` and `/v1` check bearer tokens.
//!
//! Flow: the client reads the protected-resource and authorization-server
//! metadata, registers itself (RFC 7591), sends the person to `/oauth/authorize`
//! with a PKCE S256 challenge, and exchanges the code at `/oauth/token` for an
//! hour-long access token and a rotating refresh token.
use super::suite::Person;
use super::*;
use axum::{
    Form,
    http::HeaderMap,
    response::{Html, Redirect},
};
use base64::Engine;

const CONSENT_TTL: Duration = Duration::from_secs(600);
const CODE_TTL: Duration = Duration::from_secs(300);
const FORM_TTL: Duration = Duration::from_secs(3600);

/// Sign-in state that only lives as long as the server process.
#[derive(Default)]
pub(super) struct Pending {
    consents: Mutex<HashMap<String, Consent>>,
    codes: Mutex<HashMap<String, Code>>,
    /// Token page form keys, so another site can't post to it.
    forms: Mutex<HashMap<String, (String, Instant)>>,
}

struct Consent {
    client_id: String,
    redirect_uri: String,
    challenge: String,
    state: Option<String>,
    subject: String,
    created: Instant,
}

struct Code {
    client_id: String,
    redirect_uri: String,
    challenge: String,
    subject: String,
    created: Instant,
}

pub(super) fn routes() -> Router<Arc<AuthState>> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(server_metadata),
        )
        .route("/oauth/register", post(register))
        .route("/oauth/token", post(token))
        .route(
            "/oauth/authorize",
            get(authorize_page).post(authorize_decision),
        )
        .route("/tokens", get(tokens_page).post(tokens_action))
}

/// The public address, when sign-in is set up.
fn sign_in(state: &AuthState) -> Option<&str> {
    state.suite.as_ref().and(state.public_url.as_deref())
}

fn not_set_up() -> Response {
    envelope(Err(Error::new(
        "not_found",
        "Sign-in isn't set up on this server. Start it with --public-url and the --suite-issuer, --suite-team and --suite-public-key options",
    )))
}

/// The signed-in team member, from the suite gateway's signed session.
fn person(state: &AuthState, headers: &HeaderMap) -> Option<Person> {
    state.suite.as_ref()?.person(headers)
}

fn oauth_error(status: StatusCode, code: &str, description: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"error": code, "error_description": description})),
    )
        .into_response()
}

async fn resource_metadata(State(state): State<Arc<AuthState>>) -> Response {
    let Some(public) = sign_in(&state) else {
        return not_set_up();
    };
    Json(json!({
        "resource": format!("{public}/mcp"),
        "authorization_servers": [public],
        "bearer_methods_supported": ["header"],
        "resource_name": "Hawk Scope",
    }))
    .into_response()
}

async fn server_metadata(State(state): State<Arc<AuthState>>) -> Response {
    let Some(public) = sign_in(&state) else {
        return not_set_up();
    };
    Json(json!({
        "issuer": public,
        "authorization_endpoint": format!("{public}/oauth/authorize"),
        "token_endpoint": format!("{public}/oauth/token"),
        "registration_endpoint": format!("{public}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
    }))
    .into_response()
}

#[derive(Deserialize)]
struct Registration {
    #[serde(default)]
    redirect_uris: Vec<String>,
    client_name: Option<String>,
    token_endpoint_auth_method: Option<String>,
}

async fn register(
    State(state): State<Arc<AuthState>>,
    Json(registration): Json<Registration>,
) -> Response {
    if sign_in(&state).is_none() {
        return not_set_up();
    }
    // Without a method, assume a public client using PKCE, as MCP clients are.
    let method = registration
        .token_endpoint_auth_method
        .unwrap_or_else(|| "none".into());
    let confidential = match method.as_str() {
        "none" => false,
        "client_secret_post" | "client_secret_basic" => true,
        _ => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "Use token_endpoint_auth_method none, client_secret_post or client_secret_basic",
            );
        }
    };
    let name = registration
        .client_name
        .unwrap_or_else(|| "An MCP client".into());
    let uris = registration.redirect_uris;
    match access(&state, move |l| {
        l.register_client(&name, uris, confidential)
    })
    .await
    {
        Ok((client, secret)) => {
            let mut body = json!({
                "client_id": client.id,
                "client_name": client.name,
                "redirect_uris": client.redirect_uris,
                "token_endpoint_auth_method": method,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
            });
            if let Some(secret) = secret {
                body["client_secret"] = json!(secret);
                body["client_secret_expires_at"] = json!(0);
            }
            (
                StatusCode::CREATED,
                [(header::CACHE_CONTROL, "no-store")],
                Json(body),
            )
                .into_response()
        }
        Err(error) if error.code == "invalid_redirect_uri" => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            &error.message,
        ),
        Err(error) => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            &error.message,
        ),
    }
}

/// Add query parameters to a redirect address.
fn with_query(uri: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = uri.to_owned();
    for (i, (key, value)) in pairs.iter().enumerate() {
        out.push(if i == 0 && !uri.contains('?') {
            '?'
        } else {
            '&'
        });
        out.push_str(key);
        out.push('=');
        out.push_str(&percent(value));
    }
    out
}

fn percent(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// A small page that can't be framed by another site.
fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title><style>
:root{{color-scheme:light dark;--bg:#fff;--fg:#1b1b1f;--muted:#5d5d66;--line:#d9d9e0;--accent:#1f5fd1}}
@media (prefers-color-scheme:dark){{:root{{--bg:#151518;--fg:#ececf1;--muted:#a3a3ad;--line:#33333a;--accent:#7aa7ff}}}}
body{{background:var(--bg);color:var(--fg);font:16px/1.5 system-ui,sans-serif;margin:0;padding:32px 16px}}
main{{max-width:560px;margin:0 auto}}h1{{font-size:1.4rem;margin:0 0 16px}}
p{{margin:0 0 12px}}.muted{{color:var(--muted)}}
button{{font:inherit;padding:8px 16px;border-radius:6px;border:1px solid var(--line);background:var(--bg);color:var(--fg);cursor:pointer}}
button.primary{{background:var(--accent);border-color:var(--accent);color:#fff}}
input{{font:inherit;padding:7px 10px;border-radius:6px;border:1px solid var(--line);background:var(--bg);color:var(--fg)}}
form{{display:inline}}.row{{display:flex;gap:8px;flex-wrap:wrap;align-items:center;margin:16px 0}}
code{{word-break:break-all;background:color-mix(in srgb,var(--line) 40%,transparent);padding:2px 6px;border-radius:4px}}
table{{border-collapse:collapse;width:100%}}td{{padding:8px 4px;border-top:1px solid var(--line)}}
</style></head><body><main><h1>{title}</h1>{body}</main></body></html>"#,
        title = escape(title),
    );
    (
        status,
        [
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; form-action 'self' https: http://localhost:* http://127.0.0.1:*; frame-ancestors 'none'",
            ),
        ],
        Html(html),
    )
        .into_response()
}

fn problem(status: StatusCode, message: &str) -> Response {
    page(
        status,
        "Can't sign in",
        &format!("<p>{}</p>", escape(message)),
    )
}

async fn authorize_page(
    State(state): State<Arc<AuthState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(public) = sign_in(&state).map(str::to_owned) else {
        return not_set_up();
    };
    let Some(person) = person(&state, &headers) else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "You aren't signed in to the team, or your sign-in has expired. Sign in from the team portal, then open this page again.",
        );
    };
    let param = |key: &str| params.get(key).map(String::as_str);
    let client_id = param("client_id").unwrap_or_default().to_owned();
    let client = match access(&state, move |l| l.client(&client_id)).await {
        Ok(Some(client)) => client,
        Ok(None) => {
            return problem(
                StatusCode::BAD_REQUEST,
                "This app isn't registered with Hawk Scope. Remove it and connect again.",
            );
        }
        Err(error) => return problem(StatusCode::INTERNAL_SERVER_ERROR, &error.message),
    };
    // Never redirect to an address the client didn't register.
    let redirect_uri = match param("redirect_uri") {
        Some(uri) if client.redirect_uris.iter().any(|r| r == uri) => uri.to_owned(),
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        _ => {
            return problem(
                StatusCode::BAD_REQUEST,
                "This app asked to return to an address it didn't register.",
            );
        }
    };
    let state_param = param("state").map(str::to_owned);
    let refuse = |code: &str, description: &str| {
        let mut pairs = vec![("error", code), ("error_description", description)];
        if let Some(s) = &state_param {
            pairs.push(("state", s));
        }
        Redirect::to(&with_query(&redirect_uri, &pairs)).into_response()
    };
    if param("response_type") != Some("code") {
        return refuse(
            "unsupported_response_type",
            "Only response_type=code is supported",
        );
    }
    let challenge = match (param("code_challenge"), param("code_challenge_method")) {
        (Some(challenge), Some("S256")) if (43..=128).contains(&challenge.len()) => challenge,
        _ => return refuse("invalid_request", "PKCE with S256 is required"),
    };
    if let Some(resource) = param("resource") {
        let resource = resource.trim_end_matches('/');
        if resource != public && resource != format!("{public}/mcp") {
            return refuse("invalid_target", "This server only grants access to itself");
        }
    }
    let consent_id = format!("{}{}", crate::core::id(), crate::core::id());
    let return_host = redirect_uri
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split(['/', '?']).next())
        .unwrap_or_default()
        .to_owned();
    {
        let mut consents = state.oauth.consents.lock().expect("consent lock");
        consents.retain(|_, c| c.created.elapsed() < CONSENT_TTL);
        consents.insert(
            consent_id.clone(),
            Consent {
                client_id: client.id,
                redirect_uri,
                challenge: challenge.to_owned(),
                state: state_param,
                subject: person.id.clone(),
                created: Instant::now(),
            },
        );
    }
    page(
        StatusCode::OK,
        "Allow access to Hawk Scope",
        &format!(
            r#"<p><strong>{client}</strong> wants to read and query the team's robot telemetry and save knowledge notes, as {subject}.</p>
<p class="muted">You'll go back to {host}. You can remove access by disconnecting the app.</p>
<div class="row"><form method="post" action="/oauth/authorize"><input type="hidden" name="consent" value="{consent}"><button class="primary" name="decision" value="allow">Allow</button></form>
<form method="post" action="/oauth/authorize"><input type="hidden" name="consent" value="{consent}"><button name="decision" value="cancel">Cancel</button></form></div>"#,
            client = escape(&client.name),
            subject = escape(&person.name),
            host = escape(&return_host),
            consent = consent_id,
        ),
    )
}

#[derive(Deserialize)]
struct Decision {
    consent: String,
    decision: String,
}

async fn authorize_decision(
    State(state): State<Arc<AuthState>>,
    headers: HeaderMap,
    Form(decision): Form<Decision>,
) -> Response {
    if sign_in(&state).is_none() {
        return not_set_up();
    }
    let consent = state
        .oauth
        .consents
        .lock()
        .expect("consent lock")
        .remove(&decision.consent)
        .filter(|c| c.created.elapsed() < CONSENT_TTL);
    let Some(consent) = consent else {
        return problem(
            StatusCode::BAD_REQUEST,
            "This sign-in page has expired. Go back to the app and connect again.",
        );
    };
    if person(&state, &headers).map(|p| p.id).as_deref() != Some(consent.subject.as_str()) {
        return problem(
            StatusCode::FORBIDDEN,
            "You're signed in as someone else now. Go back to the app and connect again.",
        );
    }
    let mut pairs = Vec::new();
    let code = format!("{}{}", crate::core::id(), crate::core::id());
    if decision.decision == "allow" {
        let mut codes = state.oauth.codes.lock().expect("code lock");
        codes.retain(|_, c| c.created.elapsed() < CODE_TTL);
        codes.insert(
            code.clone(),
            Code {
                client_id: consent.client_id,
                redirect_uri: consent.redirect_uri.clone(),
                challenge: consent.challenge,
                subject: consent.subject,
                created: Instant::now(),
            },
        );
        pairs.push(("code", code.as_str()));
    } else {
        pairs.push(("error", "access_denied"));
    }
    if let Some(s) = &consent.state {
        pairs.push(("state", s));
    }
    Redirect::to(&with_query(&consent.redirect_uri, &pairs)).into_response()
}

/// The client's ID and secret from the form or HTTP Basic authentication.
fn client_credentials(
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> (Option<String>, Option<String>) {
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
        .and_then(|v| String::from_utf8(v).ok())
        .and_then(|v| v.split_once(':').map(|(a, b)| (a.to_owned(), b.to_owned())));
    match basic {
        Some((id, secret)) => (Some(id), Some(secret)),
        None => (
            form.get("client_id").cloned(),
            form.get("client_secret").cloned(),
        ),
    }
}

fn pkce_matches(verifier: &str, challenge: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()))
            == challenge
}

async fn token(
    State(state): State<Arc<AuthState>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if sign_in(&state).is_none() {
        return not_set_up();
    }
    let (Some(client_id), secret) = client_credentials(&headers, &form) else {
        return oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", "Give client_id");
    };
    let id = client_id.clone();
    let client = access(&state, move |l| {
        let Some(client) = l.client(&id)? else {
            return Ok(None);
        };
        let authenticated = match (&secret, client.confidential) {
            (_, false) => true,
            (Some(secret), true) => l.verify_client_secret(&id, secret)?,
            (None, true) => false,
        };
        Ok(authenticated.then_some(client))
    })
    .await;
    match client {
        Ok(Some(_)) => {}
        Ok(None) => {
            return oauth_error(
                StatusCode::UNAUTHORIZED,
                "invalid_client",
                "Unknown client or wrong secret",
            );
        }
        Err(error) => {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &error.message,
            );
        }
    }
    let field = |key: &str| form.get(key).map(String::as_str).unwrap_or_default();
    let grant = match field("grant_type") {
        "authorization_code" => {
            let code = state
                .oauth
                .codes
                .lock()
                .expect("code lock")
                .remove(field("code"))
                .filter(|c| c.created.elapsed() < CODE_TTL);
            let valid = code.filter(|c| {
                c.client_id == client_id
                    && form
                        .get("redirect_uri")
                        .is_none_or(|r| *r == c.redirect_uri)
                    && pkce_matches(field("code_verifier"), &c.challenge)
            });
            let Some(code) = valid else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "The code is wrong, used or expired, or the verifier doesn't match",
                );
            };
            let client = client_id.clone();
            access(&state, move |l| {
                l.issue_grant(&client, &code.subject).map(Some)
            })
            .await
        }
        "refresh_token" => {
            let refresh = field("refresh_token").to_owned();
            let client = client_id.clone();
            access(&state, move |l| l.refresh_grant(&client, &refresh)).await
        }
        _ => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "Use authorization_code or refresh_token",
            );
        }
    };
    match grant {
        Ok(Some(grant)) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "access_token": grant.access_token,
                "token_type": "Bearer",
                "expires_in": grant.expires_in_seconds,
                "refresh_token": grant.refresh_token,
            })),
        )
            .into_response(),
        Ok(None) => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "This refresh token is no longer valid. Sign in again",
        ),
        Err(error) => oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            &error.message,
        ),
    }
}

fn form_key(state: &AuthState, subject: &str) -> String {
    let key = format!("{}{}", crate::core::id(), crate::core::id());
    let mut forms = state.oauth.forms.lock().expect("form lock");
    forms.retain(|_, (_, created)| created.elapsed() < FORM_TTL);
    forms.insert(key.clone(), (subject.to_owned(), Instant::now()));
    key
}

async fn tokens_listing(state: &Arc<AuthState>, person: &Person, notice: &str) -> Response {
    let owner = person.id.clone();
    let tokens = match access(state, move |l| l.tokens(Some(&owner))).await {
        Ok(tokens) => tokens,
        Err(error) => return problem(StatusCode::INTERNAL_SERVER_ERROR, &error.message),
    };
    let key = form_key(state, &person.id);
    if state.native {
        let mut rows = String::new();
        for token in tokens.iter().filter(|t| t.revoked_ms.is_none()) {
            rows.push_str(&format!(
                r#"<div class="list tokens"><div class="key"><b>{name}</b></div>
                <time data-created="{created}"></time>
                <button type="button" class="danger" data-revoke="{id}">Revoke</button></div>"#,
                name = escape(&token.name),
                created = token.created_ms,
                id = escape(&token.id),
            ));
        }
        let list = if rows.is_empty() {
            r#"<div class="pad">You have no active tokens.</div>"#.to_owned()
        } else {
            format!(
                r#"<div class="list tokens head"><span>Name</span><span>Created</span></div>{rows}"#
            )
        };
        let html = format!(
            include_str!("tokens.html"),
            subject = escape(&person.name),
            key = key,
            notice = notice,
            list = list,
        );
        return ([
            (header::CACHE_CONTROL, "no-store"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'self'; script-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"),
        ], Html(html)).into_response();
    }
    let rows: String = tokens
        .iter()
        .filter(|t| t.revoked_ms.is_none())
        .map(|t| {
            format!(
                r#"<tr><td>{name}</td><td style="text-align:right"><form method="post" action="/tokens"><input type="hidden" name="form" value="{key}"><input type="hidden" name="id" value="{id}"><button name="action" value="revoke">Revoke</button></form></td></tr>"#,
                name = escape(&t.name),
                id = escape(&t.id),
            )
        })
        .collect();
    let list = if rows.is_empty() {
        "<p class=\"muted\">You have no tokens.</p>".to_owned()
    } else {
        format!("<table>{rows}</table>")
    };
    page(
        StatusCode::OK,
        "Your Hawk Scope tokens",
        &format!(
            r#"{notice}<p class="muted">Signed in as {subject}. Create a token to connect an app or laptop to the team server.</p>
<form method="post" action="/tokens"><div class="row"><input type="hidden" name="form" value="{key}"><input name="name" placeholder="Token name, such as Laptop" maxlength="100" required><button class="primary" name="action" value="create">Create token</button></div></form>
{list}"#,
            subject = escape(&person.name),
        ),
    )
}

async fn tokens_page(State(state): State<Arc<AuthState>>, headers: HeaderMap) -> Response {
    if sign_in(&state).is_none() {
        return not_set_up();
    }
    let Some(person) = person(&state, &headers) else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "You aren't signed in to the team, or your sign-in has expired. Sign in from the team portal, then open this page again.",
        );
    };
    tokens_listing(&state, &person, "").await
}

#[derive(Deserialize)]
struct TokenAction {
    form: String,
    action: String,
    name: Option<String>,
    id: Option<String>,
}

async fn tokens_action(
    State(state): State<Arc<AuthState>>,
    headers: HeaderMap,
    Form(request): Form<TokenAction>,
) -> Response {
    let Some(public) = sign_in(&state).map(str::to_owned) else {
        return not_set_up();
    };
    let Some(person) = person(&state, &headers) else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "You aren't signed in to the team, or your sign-in has expired. Sign in from the team portal, then open this page again.",
        );
    };
    let valid_form = state
        .oauth
        .forms
        .lock()
        .expect("form lock")
        .get(&request.form)
        .is_some_and(|(owner, created)| *owner == person.id && created.elapsed() < FORM_TTL);
    if !valid_form {
        return problem(
            StatusCode::FORBIDDEN,
            "This page has expired. Open the token page again.",
        );
    }
    let owner = person.id.clone();
    let notice = match request.action.as_str() {
        "create" => {
            let name = request.name.unwrap_or_default();
            match access(&state, move |l| l.create_token(&name, Some(&owner))).await {
                Ok(issued) => format!(
                    r#"<p><strong>Copy this token now. It won't be shown again.</strong></p><p><code>{secret}</code></p>
<p class="muted">Use this token for requests to <code>{public}</code>.</p>"#,
                    secret = escape(&issued.secret),
                    public = escape(&public),
                ),
                Err(error) => format!("<p>{}</p>", escape(&error.message)),
            }
        }
        "revoke" => {
            let id = request.id.unwrap_or_default();
            let revoked = id.clone();
            match access(&state, move |l| l.revoke_token(&id, Some(&owner))).await {
                Ok(()) => {
                    forget_token(&state, &revoked);
                    "<p>Token revoked.</p>".to_owned()
                }
                Err(error) => format!("<p>{}</p>", escape(&error.message)),
            }
        }
        _ => "<p>Choose create or revoke.</p>".to_owned(),
    };
    tokens_listing(&state, &person, &notice).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_uses_s256_over_the_verifier() {
        // Challenge computed independently with Python's hashlib and base64.
        let challenge = "Ma5PV96bp-IgiREZysE-FIBUcMZKjvZsogaFfew-7w4";
        assert!(pkce_matches(
            "dBjftJeZ4CVP-mJ92K1qQSMDp7mzQjyHJ1PcrIMnosw",
            challenge
        ));
        assert!(!pkce_matches("short", challenge));
        assert!(!pkce_matches(
            "dBjftJeZ4CVP-mJ92K1qQSMDp7mzQjyHJ1PcrIMnosX",
            challenge
        ));
    }

    #[test]
    fn redirects_keep_existing_query_and_encode_values() {
        assert_eq!(
            with_query(
                "https://a.example/cb?x=1",
                &[("code", "a b"), ("state", "s&t")]
            ),
            "https://a.example/cb?x=1&code=a%20b&state=s%26t"
        );
        assert_eq!(
            with_query("https://a.example/cb", &[("code", "c")]),
            "https://a.example/cb?code=c"
        );
    }
}
