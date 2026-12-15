use crate::common::interpretation_fixture as fixture;
use crate::sync::{note, observable};
use hawk_scope::{
    core::{Library, import::ImportDestination},
    remote::Remote,
    server::{RunningServer, ServerOptions},
};
use serde_json::{Value, json};

fn serve(dir: &std::path::Path, shared: &Library) -> (RunningServer, String) {
    let token = shared.create_token("Test analyst", None).unwrap().secret;
    let server = hawk_scope::server::start(ServerOptions {
        query_slots: 1,
        ..ServerOptions::new(
            shared.root.clone(),
            "127.0.0.1:0".parse().unwrap(),
            dir.join("server-work"),
        )
    })
    .unwrap();
    (server, token)
}

fn call(method: &str, url: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let request = match method {
        "GET" => agent.get(url).force_send_body(),
        _ => agent.post(url),
    };
    let request = match token {
        Some(token) => request.header("Authorization", &format!("Bearer {token}")),
        None => request,
    };
    let mut response = match body {
        Some(body) => request.send_json(body),
        None => request.send_empty(),
    }
    .unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_json().unwrap(),
    )
}

#[test]
fn copies_join_push_and_pull_over_http_and_agents_query_with_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let shared = Library::open(dir.path().join("shared")).unwrap();
    let robot = shared
        .create_robot("Test", 2026, Some(2713), &fixture::control())
        .unwrap();
    fixture::session_a(&dir.path().join("a.wpilog"));
    fixture::import(
        &shared,
        &dir.path().join("a.wpilog"),
        &robot,
        ImportDestination::CreateSession {
            label: "Practice A".into(),
        },
    );
    let (server, token) = serve(dir.path(), &shared);
    let base = format!("http://{}", server.address);

    // No token, a wrong token: refused before any library work.
    let (status, body) = call("GET", &format!("{base}/v1/status"), None, None);
    assert_eq!(
        (status, body["error"]["code"].clone()),
        (401, json!("unauthorized"))
    );
    let (status, _) = call("GET", &format!("{base}/v1/status"), Some("hst_wrong"), None);
    assert_eq!(status, 401);

    // A copy joins, works offline, and syncs.
    let remote = Remote::new(&base, &token).unwrap();
    let copy = Library::open(dir.path().join("copy")).unwrap();
    remote.create_copy(&copy, &fixture::control()).unwrap();
    // The copy remembers its server, so later syncs need no address.
    let status = copy.sync_status(&fixture::control()).unwrap();
    assert_eq!(status.remote.as_deref(), Some(base.as_str()));
    assert_eq!(observable(&shared), observable(&copy));
    fixture::session_b(&dir.path().join("b.wpilog"));
    fixture::import(
        &copy,
        &dir.path().join("b.wpilog"),
        &robot,
        ImportDestination::CreateSession {
            label: "Practice B".into(),
        },
    );
    copy.knowledge_save(&note(&robot, "The battery sags"), &fixture::control())
        .unwrap();
    let outcome = remote.sync(&copy, &fixture::control()).unwrap();
    assert_eq!(
        (
            outcome.push.applied,
            outcome.push.conflicts,
            outcome.push.rejected
        ),
        (2, 0, 0)
    );
    assert_eq!(observable(&shared), observable(&copy));

    // An agent with no local install queries the shared library.
    let (status, names) = call(
        "GET",
        &format!("{base}/v1/names?robot={robot}"),
        Some(&token),
        None,
    );
    assert_eq!(status, 200);
    let relation = names["data"]["analytical_relations"][0]["relation"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, result) = call(
        "POST",
        &format!("{base}/v1/query"),
        Some(&token),
        Some(json!({"sql": format!("SELECT count(*) AS n FROM {relation}"), "max_rows": 10})),
    );
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["ok"], json!(true));
    assert!(result["data"]["run_id"].is_string());
    assert!(result["history_save"]["saved"].as_bool().unwrap());
    let (status, refused) = call(
        "POST",
        &format!("{base}/v1/query"),
        Some(&token),
        Some(json!({"sql": "DELETE FROM catalog.robots"})),
    );
    assert_eq!(status, 400);
    assert_eq!(refused["error"]["code"], json!("read_only_violation"));

    // A revoked token stops working once its cache entry expires; a new server
    // checks the catalog straight away.
    let id = shared.tokens(None).unwrap()[0].id.clone();
    shared.revoke_token(&id, None).unwrap();
    server.stop().unwrap();
    let server = hawk_scope::server::start(ServerOptions::new(
        shared.root.clone(),
        "127.0.0.1:0".parse().unwrap(),
        dir.path().join("server-work"),
    ))
    .unwrap();
    let (status, _) = call(
        "GET",
        &format!("http://{}/v1/status", server.address),
        Some(&token),
        None,
    );
    assert_eq!(status, 401);
    server.stop().unwrap();
}

#[test]
fn link_checks_file_ownership_before_sending_or_deleting_local_edits() {
    let dir = tempfile::tempdir().unwrap();
    let shared = Library::open(dir.path().join("shared")).unwrap();
    shared.initialize(&fixture::control()).unwrap();
    let (server, token) = serve(dir.path(), &shared);
    let remote = Remote::new(&format!("http://{}", server.address), &token).unwrap();
    let standalone = |name: &str, log: &str| {
        let library = Library::open(dir.path().join(name)).unwrap();
        let robot = library
            .create_robot(name, 2026, Some(2713), &fixture::control())
            .unwrap();
        fixture::integers(&dir.path().join(log), &[(1, 5, 7)]);
        library
            .import(&dir.path().join(log), &robot, &fixture::control())
            .unwrap();
        library
            .knowledge_save(&note(&robot, "The battery sags"), &fixture::control())
            .unwrap();
        library
    };

    // The first library sends everything to the empty shared library.
    let first = standalone("First", "a.wpilog");
    let outcome = remote.link(&first, true, &fixture::control()).unwrap();
    assert_eq!((outcome.push.applied, outcome.push.rejected), (3, 0));
    assert_eq!(observable(&shared), observable(&first));

    // Identical bytes under different robots require review before either side changes.
    let second = standalone("Second", "b.wpilog");
    let before = observable(&second);
    assert_eq!(
        remote
            .link(&second, true, &fixture::control())
            .unwrap_err()
            .code,
        "merge_conflict"
    );
    let status = second.sync_status(&fixture::control()).unwrap();
    assert!(!status.copy);
    assert_eq!(observable(&second), before);

    // Deleting its own data instead makes it a plain copy of the shared library.
    let outcome = remote.link(&second, false, &fixture::control()).unwrap();
    assert_eq!(outcome.push.applied, 0);
    assert_eq!(observable(&shared), observable(&second));
    let status = second.sync_status(&fixture::control()).unwrap();
    assert!(status.copy);
    assert_eq!(status.edits, 0);
    assert_eq!(
        std::fs::read_dir(second.root.join("originals"))
            .unwrap()
            .count(),
        1,
        "only the shared library's log is kept"
    );
    server.stop().unwrap();
}

#[test]
fn merge_populated_libraries_by_robot_and_content() {
    let dir = tempfile::tempdir().unwrap();
    let shared = Library::open(dir.path().join("shared")).unwrap();
    let robot = shared
        .create_robot("Hawk Team", 2026, Some(2713), &fixture::control())
        .unwrap();
    let miami = dir.path().join("miami.wpilog");
    let orlando = dir.path().join("orlando.wpilog");
    for (path, event) in [(&miami, "Miami"), (&orlando, "Orlando")] {
        crate::common::fixture::metadata_fixture(
            path,
            &[
                (
                    "/DriverStation/EventName",
                    "string",
                    event.as_bytes().to_vec(),
                ),
                ("/FMSInfo/MatchNumber", "int64", 5i64.to_le_bytes().to_vec()),
                ("/FMSInfo/MatchType", "int64", 2i64.to_le_bytes().to_vec()),
            ],
        );
    }
    let miami_source = shared.import(&miami, &robot, &fixture::control()).unwrap();
    let map_number = |library: &Library, robot: &str, source: &str| {
        let field = fixture::declaration(library, source, "/FMSInfo/MatchNumber");
        library
            .create_signal(
                robot,
                &hawk_scope::core::mappings::SignalInput {
                    name: "MatchIndex".into(),
                    field_ids: vec![field],
                    aliases: vec![],
                },
                &fixture::control(),
            )
            .unwrap();
    };
    map_number(&shared, &robot, &miami_source.source_id);
    let (server, token) = serve(dir.path(), &shared);
    let remote = Remote::new(&format!("http://{}", server.address), &token).unwrap();

    // The two robots have no files in common and independent identities.
    let local = Library::open(dir.path().join("local")).unwrap();
    let local_robot = local
        .create_robot("hawk   TEAM", 2026, Some(2713), &fixture::control())
        .unwrap();
    let original = local
        .import(&orlando, &local_robot, &fixture::control())
        .unwrap();
    map_number(&local, &local_robot, &original.source_id);
    let saved = local
        .knowledge_save(&note(&local_robot, "Voltage"), &fixture::control())
        .unwrap();
    let result = remote.link(&local, true, &fixture::control()).unwrap();
    assert_eq!(
        (
            result.push.applied,
            result.push.conflicts,
            result.push.rejected
        ),
        (2, 0, 0)
    );
    assert_eq!(observable(&local), observable(&shared));
    assert_eq!(local.signals(&robot, &fixture::control()).unwrap().len(), 1);
    assert_eq!(
        local
            .discover("robots", None, &fixture::control())
            .unwrap()
            .rows
            .len(),
        1
    );
    assert_eq!(
        local
            .discover("sessions", Some(&robot), &fixture::control())
            .unwrap()
            .rows
            .len(),
        2
    );
    assert_eq!(
        local
            .discover("files", Some(&robot), &fixture::control())
            .unwrap()
            .rows
            .len(),
        2
    );
    let sources = local
        .discover("sources", Some(&robot), &fixture::control())
        .unwrap();
    assert!(sources.rows.iter().any(|row| row[0] == original.source_id));
    assert_eq!(
        shared
            .knowledge_get(&saved.id, &fixture::control())
            .unwrap()
            .input
            .scope,
        hawk_scope::core::knowledge::Scope::Robot {
            robot_id: robot.clone()
        }
    );

    // A renamed copy of the same bytes requires neither upload nor replay.
    let duplicate = Library::open(dir.path().join("duplicate")).unwrap();
    let other = duplicate
        .create_robot("Hawk Team", 2026, Some(2713), &fixture::control())
        .unwrap();
    let renamed = dir.path().join("q5.wpilog");
    std::fs::copy(&orlando, &renamed).unwrap();
    assert_eq!(
        duplicate
            .import(&renamed, &other, &fixture::control())
            .unwrap()
            .source_id,
        original.source_id
    );
    let before = observable(&shared);
    let result = remote.link(&duplicate, true, &fixture::control()).unwrap();
    assert_eq!(
        (
            result.push.applied,
            result.push.conflicts,
            result.push.rejected
        ),
        (0, 0, 0)
    );
    assert_eq!(observable(&duplicate), before);
    assert_eq!(observable(&shared), before);
    assert_eq!(
        std::fs::read_dir(duplicate.root.join("originals"))
            .unwrap()
            .count(),
        2
    );
    server.stop().unwrap();
}

struct Web {
    agent: ureq::Agent,
    base: String,
}

impl Web {
    fn new(base: String) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self { agent, base }
    }
    fn get(&self, path: &str, person: Option<&str>) -> (u16, Option<String>, String) {
        let mut request = self.agent.get(format!("{}{path}", self.base));
        if let Some(person) = person {
            request = request.header("Cookie", &suite_cookie(person));
        }
        Self::read(request.call().unwrap())
    }
    fn form(
        &self,
        path: &str,
        person: Option<&str>,
        form: &[(&str, &str)],
    ) -> (u16, Option<String>, String) {
        let mut request = self.agent.post(format!("{}{path}", self.base));
        if let Some(person) = person {
            request = request.header("Cookie", &suite_cookie(person));
        }
        Self::read(request.send_form(form.iter().copied()).unwrap())
    }
    fn json(&self, path: &str, token: Option<&str>, body: Value) -> (u16, Option<String>, String) {
        let mut request = self.agent.post(format!("{}{path}", self.base));
        if let Some(token) = token {
            request = request.header("Authorization", &format!("Bearer {token}"));
        }
        Self::read(request.send_json(body).unwrap())
    }
    fn read(mut response: ureq::http::Response<ureq::Body>) -> (u16, Option<String>, String) {
        let header = [
            ureq::http::header::LOCATION,
            ureq::http::header::WWW_AUTHENTICATE,
        ]
        .iter()
        .find_map(|h| response.headers().get(h))
        .map(|v| v.to_str().unwrap().to_owned());
        let body = response.body_mut().read_to_string().unwrap();
        (response.status().as_u16(), header, body)
    }
    fn mcp(&self, token: &str, method: &str, params: Value) -> Value {
        let (status, _, body) = self.json(
            "/mcp",
            Some(token),
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        );
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["result"].take()
    }
}

const SUITE_ISSUER: &str = "https://apps.suite.test/";
const SUITE_TEAM: &str = "TTEST";

fn suite_sign_in() -> hawk_scope::server::SuiteSignIn {
    hawk_scope::server::SuiteSignIn {
        issuer: SUITE_ISSUER.into(),
        team_id: SUITE_TEAM.into(),
        public_key_pem: include_str!("../fixtures/suite/public-key.pem").into(),
    }
}

/// A suite gateway session cookie for Slack user `user`, signed like caddy-security.
fn suite_cookie(user: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({
        "sub": format!("slack:{SUITE_TEAM}:{user}"),
        "slack_team_id": SUITE_TEAM,
        "slack_user_id": user,
        "iss": SUITE_ISSUER,
        "aud": "hawk-suite",
        "roles": ["authp/user", "suite/member"],
        "name": format!("{user} Name"),
        "iat": now,
        "nbf": now - 60,
        "exp": now + 3600,
    });
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(include_bytes!(
        "../fixtures/suite/signing-key.pem"
    ))
    .unwrap();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS512),
        &claims,
        &key,
    )
    .unwrap();
    format!("theme=dark; AUTHP_ACCESS_TOKEN={token}")
}

/// The value of the hidden input `name` in a rendered page.
fn hidden(page: &str, name: &str) -> String {
    let marker = format!("name=\"{name}\" value=\"");
    let start = page
        .find(&marker)
        .unwrap_or_else(|| panic!("{name} in {page}"))
        + marker.len();
    page[start..].split('"').next().unwrap().to_owned()
}

fn query_value(location: &str, key: &str) -> Option<String> {
    location
        .split_once('?')?
        .1
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
        .map(str::to_owned)
}

#[test]
fn mcp_clients_sign_in_with_oauth_and_people_manage_tokens() {
    use base64::Engine;
    use sha2::Digest;
    let dir = tempfile::tempdir().unwrap();
    let shared = Library::open(dir.path().join("shared")).unwrap();
    shared
        .create_robot("Test", 2026, Some(2713), &fixture::control())
        .unwrap();
    let server = hawk_scope::server::start(ServerOptions {
        public_url: Some("https://scope.test/".into()),
        suite: Some(suite_sign_in()),
        ..ServerOptions::new(
            shared.root.clone(),
            "127.0.0.1:0".parse().unwrap(),
            dir.path().join("server-work"),
        )
    })
    .unwrap();
    let web = Web::new(format!("http://{}", server.address));
    let (status, _, health) = web.get("/health", None);
    assert_eq!(status, 200);
    let health: Value = serde_json::from_str(&health).unwrap();
    assert_eq!(health["status"], "ok");
    assert!(health["revision"].is_string());

    // Discovery: an unauthenticated MCP request points at the metadata.
    let (status, challenge, _) = web.json(
        "/mcp",
        None,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
    );
    assert_eq!(status, 401);
    assert_eq!(
        challenge.as_deref(),
        Some(
            "Bearer resource_metadata=\"https://scope.test/.well-known/oauth-protected-resource\""
        )
    );
    let (_, _, resource) = web.get("/.well-known/oauth-protected-resource", None);
    let resource: Value = serde_json::from_str(&resource).unwrap();
    assert_eq!(resource["resource"], json!("https://scope.test/mcp"));
    let (_, _, metadata) = web.get("/.well-known/oauth-authorization-server", None);
    let metadata: Value = serde_json::from_str(&metadata).unwrap();
    assert_eq!(
        metadata["token_endpoint"],
        json!("https://scope.test/oauth/token")
    );
    assert_eq!(
        metadata["code_challenge_methods_supported"],
        json!(["S256"])
    );

    // Registration accepts https or this computer only.
    let (status, _, _) = web.json(
        "/oauth/register",
        None,
        json!({"redirect_uris":["http://elsewhere.test/cb"]}),
    );
    assert_eq!(status, 400);
    let (status, _, client) = web.json(
        "/oauth/register",
        None,
        json!({"redirect_uris":["https://client.test/cb"],"client_name":"Test <client>"}),
    );
    assert_eq!(status, 201, "{client}");
    let client_id = serde_json::from_str::<Value>(&client).unwrap()["client_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // The person signs in through the proxy and allows access.
    let verifier = "a-verifier-long-enough-to-satisfy-pkce-rules-0123456789";
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    let authorize = format!(
        "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.test%2Fcb&code_challenge={challenge}&code_challenge_method=S256&state=xyz&resource=https%3A%2F%2Fscope.test%2Fmcp"
    );
    let (status, _, _) = web.get(&authorize, None);
    assert_eq!(status, 401, "no suite session, no consent page");
    let forged = web
        .agent
        .get(format!("{}{authorize}", web.base))
        .header("X-Token-Subject", "slack:TTEST:UADA")
        .header("X-Hawk-Slack-User", "UADA")
        .call()
        .unwrap();
    assert_eq!(
        forged.status().as_u16(),
        401,
        "identity headers alone are not trusted"
    );
    let (status, _, page) = web.get(&authorize, Some("UADA"));
    assert_eq!(status, 200);
    assert!(
        page.contains("Test &lt;client&gt;"),
        "names are escaped: {page}"
    );
    assert!(
        page.contains("as UADA Name"),
        "shows the person's name: {page}"
    );
    let consent = hidden(&page, "consent");
    let (status, _, _) = web.form(
        "/oauth/authorize",
        Some("UEVE"),
        &[("consent", &consent), ("decision", "allow")],
    );
    assert_eq!(status, 403, "another person can't use this consent");
    let (_, _, page) = web.get(&authorize, Some("UADA"));
    let (status, location, _) = web.form(
        "/oauth/authorize",
        Some("UADA"),
        &[
            ("consent", &hidden(&page, "consent")),
            ("decision", "allow"),
        ],
    );
    assert_eq!(status, 303);
    let location = location.unwrap();
    assert!(
        location.starts_with("https://client.test/cb?code="),
        "{location}"
    );
    assert_eq!(query_value(&location, "state").as_deref(), Some("xyz"));
    let code = query_value(&location, "code").unwrap();

    // Exchange the code once, with the matching verifier.
    let exchange = |code: &str, verifier: &str| {
        web.form(
            "/oauth/token",
            None,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", &client_id),
                ("redirect_uri", "https://client.test/cb"),
                ("code_verifier", verifier),
            ],
        )
    };
    let (status, _, tokens) = exchange(&code, verifier);
    assert_eq!(status, 200, "{tokens}");
    let tokens: Value = serde_json::from_str(&tokens).unwrap();
    let access = tokens["access_token"].as_str().unwrap().to_owned();
    let refresh = tokens["refresh_token"].as_str().unwrap().to_owned();
    assert_eq!(tokens["expires_in"], json!(3600));
    let (status, _, refused) = exchange(&code, verifier);
    assert_eq!(status, 400);
    assert!(refused.contains("invalid_grant"));

    // The MCP route answers with the access token.
    let init = web.mcp(
        &access,
        "initialize",
        json!({"protocolVersion":"2025-06-18"}),
    );
    assert_eq!(init["protocolVersion"], json!("2025-06-18"));
    assert!(init["instructions"].as_str().unwrap().contains("discover"));
    let listed = web.mcp(&access, "tools/list", json!({}));
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["discover", "query", "knowledge_save", "read_guide"] {
        assert!(names.contains(&expected), "{names:?}");
    }
    let robots = web.mcp(
        &access,
        "tools/call",
        json!({"name":"list_robots","arguments":{}}),
    );
    assert_eq!(robots["isError"], json!(false));
    assert!(
        robots["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Test")
    );
    let guide = web.mcp(
        &access,
        "tools/call",
        json!({"name":"read_guide","arguments":{"topic":"query"}}),
    );
    assert!(
        guide["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("# Results and explanation")
    );
    let refused = web.mcp(
        &access,
        "tools/call",
        json!({"name":"query","arguments":{"sql":"DELETE FROM catalog.robots"}}),
    );
    assert_eq!(refused["isError"], json!(true));
    assert!(
        refused["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("read_only_violation")
    );

    // Refresh tokens rotate; replaying a spent one revokes the whole grant.
    let refresh_with = |token: &str| {
        web.form(
            "/oauth/token",
            None,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", token),
                ("client_id", &client_id),
            ],
        )
    };
    let (status, _, renewed) = refresh_with(&refresh);
    assert_eq!(status, 200, "{renewed}");
    let renewed: Value = serde_json::from_str(&renewed).unwrap();
    let (status, _, _) = refresh_with(&refresh);
    assert_eq!(status, 400);
    let (status, _, _) = web.json(
        "/mcp",
        Some(renewed["access_token"].as_str().unwrap()),
        json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
    );
    assert_eq!(status, 401);

    // The token page creates and revokes personal tokens for the signed-in person.
    let (status, _, page) = web.get("/tokens", Some("UADA"));
    assert_eq!(status, 200);
    let (_, _, created) = web.form(
        "/tokens",
        Some("UADA"),
        &[
            ("form", &hidden(&page, "form")),
            ("action", "create"),
            ("name", "Laptop"),
        ],
    );
    let secret = created
        .split("<code>")
        .nth(1)
        .and_then(|s| s.split("</code>").next())
        .unwrap()
        .to_owned();
    assert!(secret.starts_with("hst_"));
    let status_with = |token: &str| {
        web.agent
            .get(format!("{}/v1/status", web.base))
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(status_with(&secret), 200);
    let (status, _, _) = web.form(
        "/tokens",
        Some("UEVE"),
        &[
            ("form", &hidden(&created, "form")),
            ("action", "revoke"),
            ("id", &hidden(&created, "id")),
        ],
    );
    assert_eq!(status, 403, "another person's form key is refused");
    let (_, _, revoked) = web.form(
        "/tokens",
        Some("UADA"),
        &[
            ("form", &hidden(&created, "form")),
            ("action", "revoke"),
            ("id", &hidden(&created, "id")),
        ],
    );
    assert!(revoked.contains("Token revoked."), "{revoked}");
    assert_eq!(
        status_with(&secret),
        401,
        "revoked on the page: refused at once"
    );
    assert_eq!(shared.tokens(Some("slack:TTEST:UADA")).unwrap().len(), 1);
    server.stop().unwrap();
}
