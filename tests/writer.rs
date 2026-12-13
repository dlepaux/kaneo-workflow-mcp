//! The writer against a mock Kaneo: the stamp on every comment a tool writes,
//! the card it names as a session starts, pauses and closes cards, and the
//! operator check. The users, ids and names are made up.

use chrono::{DateTime, TimeZone, Utc};
use kaneo_workflow_mcp::api::KaneoClient;
use kaneo_workflow_mcp::ops::{self, NewCard, Pause, Start};
use kaneo_workflow_mcp::workflow::Decision;
use kaneo_workflow_mcp::writer::{Sources, Writer};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const WS: &str = "ws1";
const OPERATOR: &str = "u-op";
const AGENTS: &str = "u-agents";
const REFUSED_READY: &str = "a READY is Ana Ruiz's go alone, and this API key is not Ana Ruiz's (KANEO_OPERATOR_USER): nothing was written; Ana Ruiz's go is the card moved into the board's Ready column on their word, by the server started with KANEO_MAY_PLACE_READY, and a READY comment or the ready label is no go";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 10, 5, 0).unwrap()
}

fn ok_json(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

async fn get(server: &MockServer, p: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ok_json(body))
        .mount(server)
        .await;
}

fn client_with(server: &MockServer, sources: &Sources) -> KaneoClient {
    KaneoClient::new(&format!("{}/api", server.uri()), "test-key".into())
        .unwrap()
        .with_writer(Writer::new(sources))
}

/// A client for the agent `agent` in session s-1, with the operator set or not.
fn client(server: &MockServer, agent: &str, operator: Option<&str>) -> KaneoClient {
    client_with(
        server,
        &Sources {
            agent: Some(agent),
            session: Some("s-1"),
            operator,
            ..Sources::default()
        },
    )
}

fn task(id: &str, number: u32, status: &str) -> Value {
    json!({
        "id": id, "title": format!("Card {number}"), "number": number, "status": status,
        "priority": "high", "projectId": "p-web", "workspaceId": WS,
        "position": 4, "userId": null
    })
}

/// WEB-58 in Doing and WEB-59 in Backlog, on a board with a Ready column,
/// accepting comments and moves. The key belongs to `key_user`; Ana Ruiz
/// (u-op) is a member of the workspace.
async fn board(server: &MockServer, key_user: &str) {
    for (id, n, status) in [("t58", 58, "doing"), ("t59", 59, "backlog")] {
        get(
            server,
            &format!("/api/task/by-ticket-id/WEB-{n}"),
            task(id, n, status),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(format!("/api/comment/{id}")))
            .respond_with(ok_json(json!({"id": "c-new", "content": "echo"})))
            .mount(server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/api/task/status/{id}")))
            .respond_with(ok_json(task(id, n, "whatever")))
            .mount(server)
            .await;
    }
    get(
        server,
        "/api/project/p-web",
        json!({"id": "p-web", "name": "Web", "slug": "WEB", "description": ""}),
    )
    .await;
    get(
        server,
        "/api/column/p-web",
        json!([
            {"id": "c0", "slug": "backlog", "name": "Backlog", "isFinal": false},
            {"id": "c1", "slug": "ready", "name": "Ready", "isFinal": false},
            {"id": "c2", "slug": "doing", "name": "Doing", "isFinal": false},
            {"id": "c3", "slug": "done", "name": "Done", "isFinal": true}
        ]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/task/tasks/p-web"))
        .and(query_param("status", "doing"))
        .respond_with(ok_json(json!({
            "data": {"id": "p-web", "columns": [
                {"id": "doing", "slug": "doing", "name": "Doing", "isFinal": false, "tasks": []}
            ], "archivedTasks": [], "plannedTasks": []},
            "pagination": {"total": 0, "page": 1, "pageSize": 100, "totalPages": 1}
        })))
        .mount(server)
        .await;
    get(
        server,
        "/api/user/me",
        json!({"id": key_user, "name": "Someone", "email": "someone@example.com",
               "image": null, "role": "user", "managedProfileFields": []}),
    )
    .await;
    get(
        server,
        &format!("/api/workspace/{WS}/members"),
        json!([
            {"id": OPERATOR, "name": "Ana Ruiz"},
            {"id": AGENTS, "name": "Agents"}
        ]),
    )
    .await;
    get(
        server,
        "/api/auth/organization/list",
        json!([{"id": WS, "name": "w", "slug": "w"}]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/project"))
        .and(query_param("workspaceId", WS))
        .respond_with(ok_json(json!([
            {"id": "p-web", "name": "Web", "slug": "WEB", "workspaceId": WS, "description": ""}
        ])))
        .mount(server)
        .await;
}

async fn writes(server: &MockServer) -> Vec<(String, String, Value)> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() != "GET")
        .map(|r| {
            let body = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
            (r.method.to_string(), r.url.path().to_owned(), body)
        })
        .collect()
}

/// Each comment written, as its first word and its last line.
async fn comments(server: &MockServer) -> Vec<(String, String)> {
    writes(server)
        .await
        .into_iter()
        .filter(|(m, p, _)| m == "POST" && p.starts_with("/api/comment/"))
        .map(|(_, _, b)| {
            let text = b["content"].as_str().unwrap();
            let first = text.split_whitespace().next().unwrap_or("").to_owned();
            (first, text.lines().last().unwrap_or("").to_owned())
        })
        .collect()
}

async fn reads_of(server: &MockServer, p: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == p)
        .count()
}

fn start<'a>(ticket: &'a str, session: &'a str) -> Start<'a> {
    Start {
        ticket,
        session,
        plan: "plan",
        serves: None,
    }
}

fn pause<'a>(ticket: &'a str, session: &'a str, needs_decision: bool) -> Pause<'a> {
    Pause {
        ticket,
        session,
        state: "half done.",
        next_step: "finish",
        needs_decision,
    }
}

fn decision(provenance: &str) -> Decision<'_> {
    Decision {
        choice: "Ship",
        reasoning: "green",
        provenance,
        overruled: None,
        covers: None,
    }
}

fn stamp(card: &str) -> String {
    format!("Stamp: agent=RUNNER-WEB-58 session=s-1 card={card}")
}

#[tokio::test]
async fn a_session_names_the_card_of_its_own_start_until_it_pauses_or_closes_it() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    let api = client(&server, "RUNNER-WEB-58", None);

    ops::comment(&api, "WEB-59", "before any start")
        .await
        .unwrap();
    // A Commander's start for another session is not this session's card.
    ops::start_card(&api, now(), &start("WEB-59", "RUNNER-WEB-59"))
        .await
        .unwrap();
    // Its own start is, whatever the case of the session name.
    ops::start_card(&api, now(), &start("WEB-58", "runner-web-58"))
        .await
        .unwrap();
    ops::comment(&api, "WEB-59", "while held").await.unwrap();
    ops::decide(
        &api,
        now(),
        "WEB-58",
        &decision("RUNNER-WEB-58 alone: tests pass"),
    )
    .await
    .unwrap();
    ops::pause_card(&api, now(), &pause("WEB-58", "RUNNER-WEB-58", false))
        .await
        .unwrap();
    ops::comment(&api, "WEB-59", "after the pause")
        .await
        .unwrap();
    ops::start_card(&api, now(), &start("WEB-58", "RUNNER-WEB-58"))
        .await
        .unwrap();
    ops::close_card(&api, now(), "WEB-58", "RUNNER-WEB-58", "PR 1")
        .await
        .unwrap();
    ops::comment(&api, "WEB-59", "after the close")
        .await
        .unwrap();

    let expected: Vec<(String, String)> = [
        ("before", "unknown"),
        ("START", "unknown"),
        ("START", "WEB-58"),
        ("while", "WEB-58"),
        ("DECISION", "WEB-58"),
        ("PAUSE", "WEB-58"),
        ("after", "unknown"),
        ("START", "WEB-58"),
        ("DONE", "WEB-58"),
        ("after", "unknown"),
    ]
    .into_iter()
    .map(|(first, card)| (first.to_owned(), stamp(card)))
    .collect();
    assert_eq!(comments(&server).await, expected);
}

#[tokio::test]
async fn the_environments_card_answers_until_a_fresh_start_replaces_it() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    let api = client_with(
        &server,
        &Sources {
            agent: Some("RUNNER-WEB-58"),
            session: Some("s-1"),
            card: Some("WEB-7"),
            ..Sources::default()
        },
    );
    ops::comment(&api, "WEB-59", "a note").await.unwrap();
    // The session has moved on from the card it was launched for.
    ops::start_card(&api, now(), &start("WEB-58", "RUNNER-WEB-58"))
        .await
        .unwrap();
    ops::comment(&api, "WEB-59", "a note").await.unwrap();
    ops::close_card(&api, now(), "WEB-58", "RUNNER-WEB-58", "PR 1")
        .await
        .unwrap();
    ops::comment(&api, "WEB-59", "a note").await.unwrap();
    let api = client_with(&server, &Sources::default());
    ops::comment(&api, "WEB-59", "a note").await.unwrap();
    let expected: Vec<(String, String)> = [
        ("a", stamp("WEB-7")),
        ("START", stamp("WEB-58")),
        ("a", stamp("WEB-58")),
        ("DONE", stamp("WEB-58")),
        ("a", stamp("WEB-7")),
        (
            "a",
            "Stamp: agent=unknown session=unknown card=unknown".to_owned(),
        ),
    ]
    .into_iter()
    .map(|(first, line)| (first.to_owned(), line))
    .collect();
    assert_eq!(comments(&server).await, expected);
}

#[tokio::test]
async fn an_edit_carries_the_editors_stamp_in_place_of_the_old_one() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    get(
        &server,
        "/api/comment/t58",
        json!([{"id": "c-1", "content": "note\n\nStamp: agent=OTHER session=s-0 card=WEB-1",
                "createdAt": "2026-10-27T09:00:00.000Z"}]),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/api/comment/c-1"))
        .respond_with(ok_json(json!({"id": "c-1", "content": "echo"})))
        .mount(&server)
        .await;
    let api = client(&server, "RUNNER-WEB-58", None);
    ops::edit_comment(
        &api,
        "WEB-58",
        "c-1",
        "note, fixed\n\nStamp: agent=OTHER session=s-0 card=WEB-1",
    )
    .await
    .unwrap();
    assert_eq!(
        writes(&server).await,
        vec![(
            "PUT".into(),
            "/api/comment/c-1".into(),
            json!({"content": format!("note, fixed\n\n{}", stamp("unknown"))})
        )]
    );
}

#[tokio::test]
async fn every_form_of_ready_is_refused_under_another_users_key() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    let api = client(&server, "WEB-COMMANDER", Some(OPERATOR));

    let err = ops::comment(&api, "WEB-59", "**READY** — Ana's go")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    let err = ops::label(&api, "WEB-59", "Ready").await.unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    let err = ops::move_card(&api, "WEB-59", "Ready", None)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    let card = NewCard {
        project: "WEB",
        title: "New",
        description: None,
        priority: None,
        column: Some("ready"),
        serves: None,
    };
    let err = ops::file_card(&api, &card).await.unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    assert!(writes(&server).await.is_empty());
    // The key's user is read once, however many checks need it.
    assert_eq!(reads_of(&server, "/api/user/me").await, 1);

    // Asking the operator for one is still the agents' to do.
    ops::comment(&api, "WEB-59", "Ready for review, Ana?")
        .await
        .unwrap();
    assert_eq!(writes(&server).await.len(), 1);
}

#[tokio::test]
async fn an_agent_sets_and_removes_operator_decision() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    get(
        &server,
        &format!("/api/label/workspace/{WS}"),
        json!([{"id": "ws-od", "name": "operator-decision", "taskId": null}]),
    )
    .await;
    get(
        &server,
        "/api/label/task/t59",
        json!([{"id": "copy-od", "name": "operator-decision", "taskId": "t59"}]),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/api/label/ws-od/task"))
        .respond_with(ok_json(
            json!({"id": "copy-od", "name": "operator-decision"}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/label/copy-od/task"))
        .respond_with(ok_json(json!({})))
        .mount(&server)
        .await;
    let api = client(&server, "WEB-COMMANDER", Some(OPERATOR));
    ops::pause_card(&api, now(), &pause("WEB-58", "WEB-COMMANDER", true))
        .await
        .unwrap();
    ops::label(&api, "WEB-59", "operator-decision")
        .await
        .unwrap();
    ops::unlabel(&api, "WEB-59", "operator-decision")
        .await
        .unwrap();
    let paths: Vec<String> = writes(&server)
        .await
        .into_iter()
        .map(|(m, p, _)| format!("{m} {p}"))
        .collect();
    assert_eq!(
        paths,
        [
            "POST /api/comment/t58",
            "PUT /api/task/status/t58",
            "PUT /api/label/ws-od/task",
            "PUT /api/label/ws-od/task",
            "DELETE /api/label/copy-od/task",
        ]
    );
    // No READY was in play, so the key's user was never read.
    assert_eq!(reads_of(&server, "/api/user/me").await, 0);
}

#[tokio::test]
async fn the_operators_own_key_and_an_unset_operator_restrict_nothing() {
    for (key_user, operator) in [(OPERATOR, Some(OPERATOR)), (AGENTS, None)] {
        let server = MockServer::start().await;
        board(&server, key_user).await;
        let api = client(&server, "WEB-COMMANDER", operator);
        ops::comment(&api, "WEB-59", "READY. go").await.unwrap();
        ops::move_card(&api, "WEB-59", "Ready", None).await.unwrap();
        ops::decide(&api, now(), "WEB-59", &decision("Ana decided"))
            .await
            .unwrap();
        assert_eq!(writes(&server).await.len(), 3, "{key_user}");
        // Unset, the operator check never reads the key's user.
        let me_reads = usize::from(operator.is_some());
        assert_eq!(reads_of(&server, "/api/user/me").await, me_reads);
    }
}

#[tokio::test]
async fn a_decision_crediting_the_operator_must_quote_them() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    let api = client(&server, "WEB-COMMANDER", Some(OPERATOR));
    let err = ops::decide(&api, now(), "WEB-59", &decision("Ana decided in session"))
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "the provenance says Ana Ruiz decided but quotes none of Ana Ruiz's words: quote them (\"...\" or a > line), or record the call as this session's own, with its evidence"
    );
    assert!(writes(&server).await.is_empty());
    for provenance in [
        "Ana, 2026-10-27: \"yes, ship it\"",
        "WEB-COMMANDER alone: the tests pass",
    ] {
        ops::decide(&api, now(), "WEB-59", &decision(provenance))
            .await
            .unwrap();
    }
    assert_eq!(writes(&server).await.len(), 2);
}

#[tokio::test]
async fn an_edit_cannot_become_an_agents_ready_or_unquoted_ruling() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    get(
        &server,
        "/api/comment/t58",
        json!([
            {"id": "c-dec", "content": "DECISION 2026-10-27 — Ship\n\nWhy: green\nProvenance: WEB-COMMANDER alone",
             "createdAt": "2026-10-27T09:00:00.000Z"},
            {"id": "c-note", "content": "a note", "createdAt": "2026-10-27T09:00:00.000Z"}
        ]),
    )
    .await;
    let api = client(&server, "WEB-COMMANDER", Some(OPERATOR));
    let err = ops::edit_comment(
        &api,
        "WEB-58",
        "c-dec",
        "DECISION 2026-10-27 — Ship\n\nWhy: green\nProvenance: Ana decided",
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().starts_with("the provenance says Ana Ruiz"),
        "{err}"
    );
    let err = ops::edit_comment(&api, "WEB-58", "c-note", "READY. go")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    assert!(writes(&server).await.is_empty());
}

/// A client for WEB-COMMANDER with the operator set and
/// `KANEO_MAY_PLACE_READY` as given.
fn placing_client(server: &MockServer, may_place_ready: Option<&str>) -> KaneoClient {
    client_with(
        server,
        &Sources {
            agent: Some("WEB-COMMANDER"),
            session: Some("s-1"),
            operator: Some(OPERATOR),
            may_place_ready,
            ..Sources::default()
        },
    )
}

/// MOB, a second board of the workspace with a Ready column, so a move can
/// cross projects. Its project list outranks the board's, which has WEB only.
async fn second_board(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/project"))
        .and(query_param("workspaceId", WS))
        .respond_with(ok_json(json!([
            {"id": "p-web", "name": "Web", "slug": "WEB", "workspaceId": WS, "description": ""},
            {"id": "p-mob", "name": "Mobile", "slug": "MOB", "workspaceId": WS, "description": ""}
        ])))
        .with_priority(1)
        .mount(server)
        .await;
    get(
        server,
        "/api/column/p-mob",
        json!([
            {"id": "m0", "slug": "backlog", "name": "Backlog", "isFinal": false},
            {"id": "m1", "slug": "ready", "name": "Ready", "isFinal": false},
            {"id": "m3", "slug": "done", "name": "Done", "isFinal": true}
        ]),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/api/task/move/t59"))
        .respond_with(ok_json(json!({
            "task": {"id": "t59", "number": 3, "projectId": "p-mob"},
            "sourceProjectId": "p-web", "destinationProjectId": "p-mob"
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/task/p-web"))
        .respond_with(ok_json(json!({"id": "t60", "number": 60})))
        .mount(server)
        .await;
}

fn into_ready() -> NewCard<'static> {
    NewCard {
        project: "WEB",
        title: "New",
        description: None,
        priority: None,
        column: Some("Ready"),
        serves: None,
    }
}

#[tokio::test]
async fn the_flag_lets_another_users_key_place_a_card_in_ready() {
    for value in ["1", "true"] {
        let server = MockServer::start().await;
        board(&server, AGENTS).await;
        second_board(&server).await;
        let api = placing_client(&server, Some(value));
        assert_eq!(
            ops::move_card(&api, "WEB-59", "Ready", None).await.unwrap(),
            "ok WEB-59 → ready"
        );
        assert_eq!(
            ops::move_card(&api, "WEB-59", "Ready", Some("MOB"))
                .await
                .unwrap(),
            "ok MOB-3 → ready"
        );
        assert_eq!(
            ops::file_card(&api, &into_ready()).await.unwrap(),
            "ok WEB-60"
        );
        let paths: Vec<String> = writes(&server)
            .await
            .into_iter()
            .map(|(m, p, b)| format!("{m} {p} {}", b["status"].as_str().unwrap_or("")))
            .collect();
        assert_eq!(
            paths,
            [
                "PUT /api/task/status/t59 ready",
                "PUT /api/task/move/t59 ",
                "POST /api/task/p-web ready",
            ],
            "{value}"
        );
        // The flag answers the column alone: the key's user is never read.
        assert_eq!(reads_of(&server, "/api/user/me").await, 0, "{value}");
    }
}

#[tokio::test]
async fn without_the_flag_or_with_a_value_it_does_not_know_ready_stays_refused() {
    for value in [None, Some(""), Some("0"), Some("yes"), Some("TRUE")] {
        let server = MockServer::start().await;
        board(&server, AGENTS).await;
        second_board(&server).await;
        let api = placing_client(&server, value);
        for project in [None, Some("MOB")] {
            let err = ops::move_card(&api, "WEB-59", "Ready", project)
                .await
                .unwrap_err();
            assert_eq!(err.to_string(), REFUSED_READY, "{value:?} {project:?}");
        }
        let err = ops::file_card(&api, &into_ready()).await.unwrap_err();
        assert_eq!(err.to_string(), REFUSED_READY, "{value:?}");
        assert!(writes(&server).await.is_empty(), "{value:?}");
    }
}

#[tokio::test]
async fn the_flag_leaves_every_other_ready_the_operators() {
    let server = MockServer::start().await;
    board(&server, AGENTS).await;
    get(
        &server,
        "/api/comment/t58",
        json!([{"id": "c-note", "content": "a note", "createdAt": "2026-10-27T09:00:00.000Z"}]),
    )
    .await;
    let api = placing_client(&server, Some("1"));
    let err = ops::comment(&api, "WEB-59", "**READY** — Ana's go")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    let err = ops::edit_comment(&api, "WEB-58", "c-note", "READY. go")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    let err = ops::label(&api, "WEB-59", "ready").await.unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    let err = ops::decide(&api, now(), "WEB-59", &decision("Ana decided"))
        .await
        .unwrap_err();
    assert!(
        err.to_string().starts_with("the provenance says Ana Ruiz"),
        "{err}"
    );
    assert!(writes(&server).await.is_empty());
}

#[tokio::test]
async fn the_operators_own_key_places_a_card_in_ready_with_or_without_the_flag() {
    for value in [None, Some("1")] {
        let server = MockServer::start().await;
        board(&server, OPERATOR).await;
        second_board(&server).await;
        let api = placing_client(&server, value);
        ops::move_card(&api, "WEB-59", "Ready", None).await.unwrap();
        ops::move_card(&api, "WEB-59", "Ready", Some("MOB"))
            .await
            .unwrap();
        ops::file_card(&api, &into_ready()).await.unwrap();
        ops::comment(&api, "WEB-59", "READY. go").await.unwrap();
        assert_eq!(writes(&server).await.len(), 4, "{value:?}");
    }
}

#[tokio::test]
async fn a_failed_read_of_the_keys_user_fails_the_write_and_is_read_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/user/me"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    board(&server, AGENTS).await;
    let api = client(&server, "WEB-COMMANDER", Some(OPERATOR));
    let err = ops::comment(&api, "WEB-59", "READY").await.unwrap_err();
    assert!(err.to_string().contains("503"), "{err}");
    let err = ops::comment(&api, "WEB-59", "READY").await.unwrap_err();
    assert_eq!(err.to_string(), REFUSED_READY);
    assert!(writes(&server).await.is_empty());
    assert_eq!(reads_of(&server, "/api/user/me").await, 2);
}
