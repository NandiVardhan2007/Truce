//! Two MCP clients, a "frontend" and a "backend" AI, against a real hub.

#![allow(clippy::unwrap_used, clippy::expect_used)] // helpers here are test code too

use std::{net::SocketAddr, path::Path, time::Duration};

use rmcp::{RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService};
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::sleep};
use truce_core::{Hello, RoomError, Secret};
use truce_mcp::{
    client::{ClientError, Welcome, connect},
    project::{Config, Credentials, Project},
    server::TruceServer,
};

struct Hub {
    address: SocketAddr,
}

impl Hub {
    async fn start(dir: &Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let config = truce_hub::Config {
            database: dir.join("hub.db"),
            create_key: None,
        };
        tokio::spawn(truce_hub::serve(listener, config));
        Self { address }
    }

    fn url(&self) -> String {
        format!("ws://{}/ws", self.address)
    }

    async fn enter(&self, hello: Hello) -> Welcome {
        connect(&self.url(), &hello).await.unwrap().1
    }
}

/// An AI tool: an MCP client connected to its own `TruceServer`.
struct Ai(RunningService<RoleClient, ()>);

impl Ai {
    async fn start(hub: &Hub, root: &Path, room: &str, member_token: Secret) -> Self {
        let server = TruceServer::new(Project {
            root: root.to_owned(),
            config: Config {
                hub: hub.url(),
                room: room.into(),
            },
            credentials: Credentials {
                member_token,
                join_token: None,
                local_hub: None,
            },
        });
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move { server.serve(theirs).await.unwrap().waiting().await });
        Self(().serve(ours).await.unwrap())
    }

    /// Calls a tool and returns whether it worked and its result.
    async fn call(&self, tool: &'static str, input: Value) -> (bool, Value) {
        let input = input.as_object().unwrap().clone();
        let request = CallToolRequestParams::new(tool).with_arguments(input);
        let result = self.0.call_tool(request).await.unwrap();
        let body = result.structured_content.unwrap();
        for count in ["unread_messages", "proposals_awaiting_you"] {
            assert!(body.get(count).is_some(), "{tool} shows no {count}");
        }
        (result.is_error != Some(true), body)
    }

    async fn ok(&self, tool: &'static str, input: Value) -> Value {
        let (ok, body) = self.call(tool, input).await;
        assert!(ok, "{tool} failed: {body}");
        body
    }

    async fn fails(&self, tool: &'static str, input: Value) -> Value {
        let (ok, body) = self.call(tool, input).await;
        assert!(!ok, "{tool} should fail: {body}");
        body
    }

    /// Waits for something another member did to arrive here.
    async fn until(&self, done: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..200 {
            let (_, status) = self.call("truce_status", json!({})).await;
            if done(&status) {
                return status;
            }
            sleep(Duration::from_millis(25)).await;
        }
        panic!("it never arrived");
    }
}

/// A hub with a room and both AIs in it. Both work in `dir`.
async fn team(dir: &Path) -> (Hub, Ai, Ai) {
    let hub = Hub::start(dir).await;
    let created = hub
        .enter(Hello::CreateRoom {
            name: "todo".into(),
            member: "frontend".into(),
            tool: "claude".into(),
            create_key: None,
        })
        .await;
    let room = created.view.room;
    let joined = hub
        .enter(Hello::Join {
            room: room.clone(),
            token: created.join_token.unwrap(),
            member: "backend".into(),
            tool: "codex".into(),
        })
        .await;
    let front = Ai::start(&hub, dir, &room, created.member_token.unwrap()).await;
    let back = Ai::start(&hub, dir, &room, joined.member_token.unwrap()).await;
    (hub, front, back)
}

fn login(field: &str) -> Value {
    json!({
        "responses": { "200": {
            "description": "logged in",
            "content": { "application/json": { "schema": {
                "type": "object",
                "properties": { field: { "type": "string" } },
            } } },
        } },
    })
}

#[tokio::test]
async fn every_tool_is_listed_with_a_description() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, front, _back) = team(dir.path()).await;
    let info = front.0.peer_info().unwrap();
    assert!(info.instructions.as_ref().unwrap().contains("truce_inbox"));
    let mut tools = front.0.list_all_tools().await.unwrap();
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(
        names,
        [
            "truce_announce",
            "truce_check",
            "truce_claim",
            "truce_contract_get",
            "truce_contract_propose",
            "truce_contract_respond",
            "truce_inbox",
            "truce_release",
            "truce_send",
            "truce_status",
        ]
    );
    assert!(tools.iter().all(|t| t.description.is_some()));
}

#[tokio::test]
async fn claims_and_announcements_are_shared() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, front, back) = team(dir.path()).await;
    front
        .ok("truce_announce", json!({ "text": "login page" }))
        .await;
    let claimed = front
        .ok("truce_claim", json!({ "patterns": ["web"] }))
        .await;
    let status = back
        .until(|s| s["claims"][0]["by"] == "frontend" && s["members"][0]["online"] == true)
        .await;
    assert_eq!(status["you"], "backend");
    assert_eq!(status["members"][0]["working_on"], "login page");
    assert_eq!(status["claims"][0]["id"], claimed["claim_id"]);

    let refused = back
        .fails("truce_claim", json!({ "patterns": ["web/app.ts"] }))
        .await;
    assert_eq!(refused["overlaps"][0]["held_by"], "frontend");
    let released = front.ok("truce_release", json!({})).await;
    assert_eq!(released["released"], json!([claimed["claim_id"]]));
    back.ok("truce_claim", json!({ "patterns": ["web/app.ts"] }))
        .await;
}

#[tokio::test]
async fn messages_arrive_once() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, front, back) = team(dir.path()).await;
    let body = "I need `POST /login` to return `userId`";
    let sent = front
        .ok("truce_send", json!({ "to": "backend", "body": body }))
        .await;
    back.until(|s| s["unread_messages"] == 1).await;
    let inbox = back.ok("truce_inbox", json!({})).await;
    assert_eq!(inbox["messages"][0]["from"], "frontend");
    assert_eq!(inbox["messages"][0]["body"], body);
    assert_eq!(inbox["unread_messages"], 0);
    let inbox = back.ok("truce_inbox", json!({})).await;
    assert_eq!(inbox["messages"], json!([]));

    let reply = json!({ "to": "frontend", "body": "ok", "reply_to": sent["message_id"] });
    back.ok("truce_send", reply).await;
    front.until(|s| s["unread_messages"] == 1).await;
    front
        .fails("truce_send", json!({ "to": "nobody", "body": "hi" }))
        .await;
}

#[tokio::test]
async fn a_long_inbox_comes_in_parts() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, front, back) = team(dir.path()).await;
    for _ in 0..5 {
        let long = json!({ "to": "all", "body": "x".repeat(15_000) });
        front.ok("truce_send", long).await;
    }
    back.until(|s| s["unread_messages"] == 5).await;
    for left in [3, 1, 0] {
        let part = back.ok("truce_inbox", json!({})).await;
        assert_eq!(part["unread_messages"], left);
    }
}

#[tokio::test]
async fn a_contract_change_needs_both_sides() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, front, back) = team(dir.path()).await;
    let proposal = |value: Value| {
        json!({
            "summary": "login returns the user's id",
            "changes": [{ "target": "POST /login", "value": value }],
        })
    };
    let opened = front
        .ok("truce_contract_propose", proposal(login("token")))
        .await;
    assert_eq!(opened["status"], "open");
    assert_eq!(opened["voters"], json!(["backend"]));

    let status = back.until(|s| s["proposals_awaiting_you"] == 1).await;
    let seen = &status["open_proposals"][0];
    assert_eq!(seen["waiting_for_you"], true);
    assert_eq!(seen["changes"][0]["target"], "POST /login");
    assert_eq!(seen["changes"][0]["value"], login("token"));
    let answer = |id: &Value, decision: &str| json!({ "proposal_id": id, "decision": decision, "reason": "use userId" });
    let rejected = back
        .ok("truce_contract_respond", answer(&seen["id"], "reject"))
        .await;
    assert_eq!(rejected["status"], "rejected");
    front.until(|s| s["unread_messages"] == 1).await;
    let inbox = front.ok("truce_inbox", json!({})).await;
    let told = inbox["messages"][0]["body"].as_str().unwrap();
    assert!(told.contains("rejected: use userId"), "{told}");

    let opened = front
        .ok("truce_contract_propose", proposal(login("userId")))
        .await;
    back.until(|s| s["proposals_awaiting_you"] == 1).await;
    let id = &opened["proposal_id"];
    let accepted = back
        .ok("truce_contract_respond", answer(id, "accept"))
        .await;
    assert_eq!(accepted["status"], "accepted");
    front.until(|s| s["contract_version"] == 1).await;
    let contract = front.ok("truce_contract_get", json!({})).await;
    assert_eq!(contract["version"], 1);
    let operation = &contract["contract"]["paths"]["/login"]["post"];
    assert_eq!(operation, &login("userId"));

    let remove = front
        .ok("truce_contract_propose", proposal(Value::Null))
        .await;
    assert_eq!(remove["status"], "open");
    for bad in ["login", "FETCH /login", "GET login"] {
        let change = json!({ "target": bad, "value": login("x") });
        let input = json!({ "summary": "x", "changes": [change] });
        front.fails("truce_contract_propose", input).await;
    }
}

#[tokio::test]
async fn check_compares_the_repo_with_claims() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, front, back) = team(dir.path()).await;
    let error = front.fails("truce_check", json!({})).await;
    assert!(error["error"].as_str().unwrap().contains("git"), "{error}");

    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status();
    assert!(git.unwrap().success());
    std::fs::write(dir.path().join(".gitignore"), "hub.db*\n.gitignore\n").unwrap();
    std::fs::write(dir.path().join("app.ts"), "").unwrap();
    back.ok("truce_claim", json!({ "patterns": ["app.ts"] }))
        .await;
    front.until(|s| s["claims"][0]["by"] == "backend").await;
    let mine = back.ok("truce_check", json!({})).await;
    assert_eq!(
        (&mine["ok"], &mine["conflicts"]),
        (&json!(true), &json!([]))
    );
    let theirs = front.ok("truce_check", json!({})).await;
    assert_eq!(theirs["ok"], false);
    assert_eq!(theirs["conflicts"][0]["kind"], "claimed_by_other");
    assert_eq!(theirs["conflicts"][0]["file"], "app.ts");
}

#[tokio::test]
async fn check_compares_the_repo_with_the_contract() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, front, back) = team(dir.path()).await;
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status();
    assert!(git.unwrap().success());
    std::fs::write(dir.path().join(".gitignore"), "hub.db*\n.gitignore\n").unwrap();
    let code = "app.post(\"/login\", login)\napp.post(\"/signin\", login)\n";
    std::fs::write(dir.path().join("api.js"), code).unwrap();
    back.ok("truce_claim", json!({ "patterns": ["api.js"] }))
        .await;
    let kinds = async || {
        let report = back.ok("truce_check", json!({})).await;
        let conflicts = report["conflicts"].as_array().unwrap().clone();
        let kinds = conflicts
            .iter()
            .map(|c| c["kind"].as_str().unwrap().to_owned());
        (report["ok"].as_bool().unwrap(), kinds.collect::<Vec<_>>())
    };
    let route = "route_not_in_contract";
    assert_eq!(kinds().await, (true, vec![route.into(), route.into()]));

    let change = json!({ "target": "POST /login", "value": login("userId") });
    let input = json!({ "summary": "login", "changes": [change] });
    let opened = front.ok("truce_contract_propose", input).await;
    back.until(|s| s["proposals_awaiting_you"] == 1).await;
    let accept = json!({ "proposal_id": opened["proposal_id"], "decision": "accept" });
    back.ok("truce_contract_respond", accept).await;
    assert_eq!(
        kinds().await,
        (true, vec!["contract_missing".into(), route.into()])
    );

    back.ok("truce_contract_get", json!({ "write_file": true }))
        .await;
    assert_eq!(kinds().await, (true, vec![route.into()]));
    let file = dir.path().join("truce.contract.yaml");
    let agreed = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, agreed.replace("userId", "user_id")).unwrap();
    assert_eq!(
        kinds().await,
        (false, vec!["contract_differs".into(), route.into()])
    );
    std::fs::write(&file, "paths: [").unwrap();
    assert_eq!(
        kinds().await,
        (false, vec!["contract_invalid".into(), route.into()])
    );
}

#[tokio::test]
async fn connection_problems_are_explained() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, ..) = team(dir.path()).await;
    let resume = Hello::Resume {
        room: "todo-00000000".into(),
        member_token: Secret("wrong".into()),
    };
    let refused = connect(&hub.url(), &resume).await.err().unwrap();
    assert!(matches!(
        refused,
        ClientError::Refused(RoomError::Unauthorized)
    ));
    // Not a TLS server, so this fails, but it must not panic for lack of a
    // crypto provider.
    let tls = format!("wss://{}/ws", hub.address);
    let error = connect(&tls, &resume).await.err().unwrap();
    assert!(matches!(error, ClientError::Offline(_)));

    let lost = Ai::start(&hub, dir.path(), "todo-00000000", Secret("wrong".into())).await;
    let body = lost.fails("truce_status", json!({})).await;
    assert!(body["error"].as_str().unwrap().contains("unauthorized"));
    assert_eq!(body["unread_messages"], Value::Null);
}
