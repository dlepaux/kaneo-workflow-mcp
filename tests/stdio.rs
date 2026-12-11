//! The built binary over stdio, as an MCP client runs it: handshake, the tool
//! list, and one call that reaches a mock Kaneo.

use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BIN: &str = env!("CARGO_BIN_EXE_kaneo-workflow-mcp");

/// What the writer reads from the environment. A test sets them itself, so a
/// value set where the tests run never leaks into one.
const WRITER_ENV: [&str; 6] = [
    "KANEO_AGENT",
    "KANEO_SESSION",
    "KANEO_CARD",
    "KANEO_OPERATOR_USER",
    "KANEO_MAY_PLACE_READY",
    "KANEO_PRESENCE_DIR",
];

fn bin() -> Command {
    let mut c = Command::new(BIN);
    for var in WRITER_ENV {
        c.env_remove(var);
    }
    c
}

struct Session {
    _child: Child,
    stdin: ChildStdin,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
}

impl Session {
    fn spawn(url: &str) -> Self {
        Self::spawn_with(url, &[])
    }

    fn spawn_with(url: &str, env: &[(&str, &str)]) -> Self {
        let mut child = bin()
            .envs(env.iter().copied())
            .env("KANEO_API_URL", url)
            .env("KANEO_API_KEY", "test-key")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            _child: child,
            stdin,
            stdout,
        }
    }

    async fn send(&mut self, msg: Value) {
        let line = format!("{msg}\n");
        self.stdin.write_all(line.as_bytes()).await.unwrap();
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        // Bounded: the server answers each request with exactly one line.
        for _ in 0..16 {
            let line = self
                .stdout
                .next_line()
                .await
                .unwrap()
                .expect("server closed stdout");
            let msg: Value = serde_json::from_str(&line).unwrap();
            if msg["id"] == json!(id) {
                return msg;
            }
        }
        panic!("no response to request {id}");
    }

    async fn handshake(&mut self) -> Value {
        let init = self
            .request(
                1,
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": "test", "version": "0"}}),
            )
            .await;
        assert_eq!(init["result"]["serverInfo"]["name"], "kaneo-workflow-mcp");
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        init
    }
}

#[tokio::test]
async fn lists_exactly_its_tools() {
    let mut s = Session::spawn("http://127.0.0.1:9");
    s.handshake().await;
    let list = s.request(2, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    // MCP requires an object input schema for every tool, the argument-less
    // `projects` included.
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
    }
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "board_digest",
            "card_activity",
            "card_brief",
            "close_card",
            "comment",
            "decide",
            "delete_comment",
            "edit_card",
            "edit_comment",
            "edit_project_description",
            "file_card",
            "find",
            "label",
            "link",
            "list_cards",
            "move_card",
            "pause_card",
            "project_info",
            "projects",
            "start_card",
            "unlabel",
            "unlink"
        ]
    );
}

#[tokio::test]
async fn a_write_answers_ok_id_and_an_error_is_a_tool_error() {
    let kaneo = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/task/by-ticket-id/WEB-58"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "t58", "title": "t", "number": 58, "status": "doing", "projectId": "p"
        })))
        .mount(&kaneo)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/comment/t58"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "c1"})))
        .mount(&kaneo)
        .await;

    let mut s = Session::spawn(&kaneo.uri());
    s.handshake().await;
    let ok = s
        .request(
            2,
            "tools/call",
            json!({"name": "comment", "arguments": {"ticket": "WEB-58", "text": "hello"}}),
        )
        .await;
    assert_eq!(ok["result"]["content"][0]["text"], "ok c1");
    assert_ne!(ok["result"]["isError"], json!(true));

    let bad = s
        .request(
            3,
            "tools/call",
            json!({"name": "comment", "arguments": {"ticket": "nope", "text": "hello"}}),
        )
        .await;
    assert_eq!(bad["result"]["isError"], json!(true));
    assert_eq!(
        bad["result"]["content"][0]["text"],
        "error: ticket \"nope\" is not of the form ABC-12"
    );
}

#[tokio::test]
async fn exits_with_a_message_when_the_env_is_missing() {
    let out = Command::new(BIN)
        .env_remove("KANEO_API_URL")
        .env("KANEO_API_KEY", "k")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "kaneo-workflow-mcp: KANEO_API_URL is not set"
    );
}

#[tokio::test]
async fn answers_version_without_any_env_and_refuses_unknown_arguments() {
    let run = |arg: &'static str| {
        Command::new(BIN)
            .arg(arg)
            .env_remove("KANEO_API_URL")
            .env_remove("KANEO_API_KEY")
            .stdin(Stdio::null())
            .output()
    };
    let version = run("--version").await.unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        concat!("kaneo-workflow-mcp ", env!("CARGO_PKG_VERSION"))
    );
    let unknown = run("--serve").await.unwrap();
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown argument \"--serve\""));
}

#[tokio::test]
async fn no_tool_takes_a_date_or_speaks_of_sprints() {
    // Cards keep no dates and boards run no sprints since 2.0: neither the
    // instructions nor any tool, argument or description may offer them.
    let mut s = Session::spawn("http://127.0.0.1:9");
    let init = s.handshake().await;
    let list = s.request(2, "tools/list", json!({})).await;
    for tool in ["file_card", "edit_card"] {
        let t = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == tool)
            .unwrap();
        let props = t["inputSchema"]["properties"].as_object().unwrap();
        assert!(!props.contains_key("start"), "{tool} takes a start date");
        assert!(!props.contains_key("due"), "{tool} takes a due date");
    }
    let said = format!("{} {}", init["result"]["instructions"], list["result"]).to_lowercase();
    for word in ["sprint", "due date", "start date"] {
        assert!(!said.contains(word), "the server still mentions {word:?}");
    }
}

/// A Kaneo with the board WEB, without the epic line, and its whole board
/// on one page: WEB-1 dated, WEB-2 not.
async fn one_board() -> MockServer {
    let kaneo = MockServer::start().await;
    let get = |p: &str, body: Value| {
        Mock::given(method("GET"))
            .and(path(p.to_owned()))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
    };
    get(
        "/api/auth/organization/list",
        json!([{"id": "ws1", "name": "w", "slug": "w"}]),
    )
    .mount(&kaneo)
    .await;
    get(
        "/api/project",
        json!([{"id": "p-web", "name": "Web", "slug": "WEB", "description": ""}]),
    )
    .mount(&kaneo)
    .await;
    get(
        "/api/task/tasks/p-web",
        json!({
            "data": {"columns": [
                {"slug": "backlog", "name": "Backlog", "tasks": [
                    {"id": "t1", "title": "a", "number": 1, "status": "backlog", "projectId": "p-web",
                     "dueDate": "2026-11-01T22:59:00.000Z"},
                    {"id": "t2", "title": "b", "number": 2, "status": "backlog", "projectId": "p-web"}
                ]}
            ]},
            "pagination": {"totalPages": 1}
        }),
    )
    .mount(&kaneo)
    .await;
    kaneo
}

fn command(kaneo: &MockServer, args: &[&str]) -> Command {
    let mut c = bin();
    c.args(args)
        .env("KANEO_API_URL", format!("{}/api", kaneo.uri()))
        .env("KANEO_API_KEY", "test-key")
        .stdin(Stdio::null());
    c
}

#[tokio::test]
async fn clear_dates_prints_the_count_and_the_tickets_and_refuses_bad_arguments() {
    let kaneo = one_board().await;
    for args in [
        &["clear-dates", "web", "--dry-run"][..],
        &["clear-dates", "--dry-run", "WEB"][..],
    ] {
        let out = command(&kaneo, args).output().await.unwrap();
        assert!(out.status.success(), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "would clear dates on 1 card: WEB-1\n"
        );
    }
    let calls = kaneo.received_requests().await.unwrap();
    assert!(calls.iter().all(|r| r.method.as_str() == "GET"));
    for args in [
        &["clear-dates"][..],
        &["clear-dates", "--dry-run"][..],
        &["clear-dates", "WEB", "OPS"][..],
        &["clear-dates", "WEB", "--force"][..],
    ] {
        let out = command(&kaneo, args).output().await.unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
    }
}

#[tokio::test]
async fn unserved_runs_without_any_sprint_configuration() {
    let kaneo = one_board().await;
    let out = command(&kaneo, &["unserved", "WEB"])
        .env_remove("KANEO_SPRINT_PROJECT")
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "WEB\tepic checks are off: no \"Epic label: epic\" line\n"
    );
}

#[tokio::test]
async fn a_comment_carries_the_stamp_of_the_environment() {
    let kaneo = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/task/by-ticket-id/WEB-58"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "t58", "title": "t", "number": 58, "status": "doing", "projectId": "p"
        })))
        .mount(&kaneo)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/comment/t58"))
        .and(body_json(json!({
            "content": "hello\n\nStamp: agent=RUNNER-WEB-58 session=s-1 card=WEB-58"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "c1"})))
        .mount(&kaneo)
        .await;

    let mut s = Session::spawn_with(
        &kaneo.uri(),
        &[
            ("KANEO_AGENT", "RUNNER-WEB-58"),
            ("KANEO_SESSION", "s-1"),
            ("KANEO_CARD", "WEB-58"),
        ],
    );
    s.handshake().await;
    let ok = s
        .request(
            2,
            "tools/call",
            json!({"name": "comment", "arguments": {"ticket": "WEB-58", "text": "hello"}}),
        )
        .await;
    assert_eq!(ok["result"]["content"][0]["text"], "ok c1");
}

#[tokio::test]
async fn whoami_prints_the_keys_user_id_and_name() {
    let kaneo = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/user/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "u-1", "name": "Ana Ruiz", "email": "ana@example.com"
        })))
        .mount(&kaneo)
        .await;
    let out = command(&kaneo, &["whoami"]).output().await.unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "u-1\tAna Ruiz\n");
}

/// The startup lines on stderr, under the agents' key with an operator set.
/// stdin is closed, so the server stops at the handshake that follows them.
async fn startup_lines(may_place_ready: Option<&str>) -> String {
    let me = ResponseTemplate::new(200).set_body_json(json!({
        "id": "u-agents", "name": "Agents", "email": "agents@example.com",
        "image": null, "role": "user", "managedProfileFields": []
    }));
    startup_lines_with(me, may_place_ready).await
}

async fn startup_lines_with(me: ResponseTemplate, may_place_ready: Option<&str>) -> String {
    let kaneo = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/user/me"))
        .respond_with(me)
        .mount(&kaneo)
        .await;
    let mut c = command(&kaneo, &[]);
    c.env("KANEO_OPERATOR_USER", "u-op");
    if let Some(v) = may_place_ready {
        c.env("KANEO_MAY_PLACE_READY", v);
    }
    let out = c.output().await.unwrap();
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[tokio::test]
async fn the_startup_line_says_when_a_move_into_ready_is_allowed() {
    const REFUSED: &str = "kaneo-workflow-mcp: the key is not the operator's: a READY, and a DECISION crediting the operator without a quote, are refused\n";
    const ALLOWED: &str = "kaneo-workflow-mcp: the key is not the operator's: a READY comment or label, and a DECISION crediting the operator without a quote, are refused; a move into Ready is allowed (KANEO_MAY_PLACE_READY)\n";
    let unset = startup_lines(None).await;
    assert!(unset.starts_with(REFUSED), "{unset}");
    for value in ["1", "true"] {
        let set = startup_lines(Some(value)).await;
        assert!(set.starts_with(ALLOWED), "{value}: {set}");
    }
    // A value it does not know is refused like unset, and named.
    let typo = startup_lines(Some("yes")).await;
    let warning = "kaneo-workflow-mcp: warning: KANEO_MAY_PLACE_READY is \"yes\", not 1 or true, so a move into Ready stays refused\n";
    assert!(typo.starts_with(&format!("{warning}{REFUSED}")), "{typo}");
}

#[tokio::test]
async fn a_failed_read_at_startup_still_says_a_move_into_ready_is_allowed() {
    const ALLOWED: &str =
        "kaneo-workflow-mcp: a move into Ready is allowed under any key (KANEO_MAY_PLACE_READY)\n";
    let set = startup_lines_with(ResponseTemplate::new(503), Some("1")).await;
    let mut lines = set.lines();
    assert!(
        lines
            .next()
            .is_some_and(|l| l.contains("warning: could not read the key's user")),
        "{set}"
    );
    assert!(set.contains(ALLOWED), "{set}");
    let unset = startup_lines_with(ResponseTemplate::new(503), None).await;
    assert!(!unset.contains("allowed"), "{unset}");
}
