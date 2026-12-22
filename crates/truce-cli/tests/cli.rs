//! Runs the real binary, the way people and AI tools do.

#![allow(clippy::unwrap_used, clippy::expect_used)] // helpers here are test code too

use std::{net::TcpListener, path::Path, process::Stdio, time::Duration};

use rmcp::{
    RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService,
    transport::TokioChildProcess,
};
use serde_json::Value;
use tokio::{
    process::{Child, Command},
    time::sleep,
};
use truce_core::Hello;
use truce_mcp::client::connect;

fn truce() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_truce"));
    command
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("TRUCE_CREATE_KEY")
        .kill_on_drop(true);
    command
}

fn free_address() -> String {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    free.local_addr().unwrap().to_string()
}

fn start_hub(address: &str, dir: &Path) -> Child {
    truce()
        .args(["hub", "--listen", address, "--database"])
        .arg(dir.join("hub.db"))
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

type Ai = RunningService<RoleClient, ()>;

async fn call(ai: &Ai, tool: &'static str, input: Value) -> (bool, Value) {
    let input = input.as_object().unwrap().clone();
    let request = CallToolRequestParams::new(tool).with_arguments(input);
    let result = ai.call_tool(request).await.unwrap();
    let ok = result.is_error != Some(true);
    (ok, result.structured_content.unwrap())
}

#[tokio::test]
async fn the_mcp_server_survives_a_hub_restart() {
    let dir = tempfile::tempdir().unwrap();
    let address = free_address();
    let mut hub = start_hub(&address, dir.path());

    let url = format!("ws://{address}/ws");
    let hello = Hello::CreateRoom {
        name: "todo".into(),
        member: "frontend".into(),
        tool: "claude".into(),
        create_key: None,
    };
    let mut created = connect(&url, &hello).await;
    for _ in 0..100 {
        if created.is_ok() {
            break;
        }
        sleep(Duration::from_millis(50)).await;
        created = connect(&url, &hello).await;
    }
    let welcome = created.unwrap().1;
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join("web")).unwrap();
    std::fs::create_dir(project.join(".truce")).unwrap();
    let config = format!("hub = \"{url}\"\nroom = \"{}\"\n", welcome.view.room);
    std::fs::write(project.join("truce.toml"), config).unwrap();
    let token = welcome.member_token.unwrap().0;
    let credentials = format!("member_token = \"{token}\"\n");
    std::fs::write(project.join(".truce/credentials.toml"), credentials).unwrap();

    // From a subfolder, to check that the project is found.
    let mut command = truce();
    command.arg("mcp").current_dir(project.join("web"));
    let ai = ().serve(TokioChildProcess::new(command).unwrap()).await.unwrap();
    let claim = serde_json::json!({ "patterns": ["web"] });
    let (ok, body) = call(&ai, "truce_claim", claim).await;
    assert!(ok, "{body}");

    hub.kill().await.unwrap();
    let nothing = || serde_json::json!({});
    let mut offline = call(&ai, "truce_status", nothing()).await;
    for _ in 0..20 {
        if !offline.0 {
            break;
        }
        sleep(Duration::from_millis(50)).await;
        offline = call(&ai, "truce_status", nothing()).await;
    }
    let error = offline.1["error"].as_str().expect("an error while offline");
    assert!(error.contains("not connected"), "{error}");
    assert!(!error.contains(&token));

    let _hub = start_hub(&address, dir.path());
    let mut back = call(&ai, "truce_status", nothing()).await;
    for _ in 0..5 {
        if back.0 {
            break;
        }
        back = call(&ai, "truce_status", nothing()).await;
    }
    assert_eq!(back.1["claims"][0]["by"], "frontend", "{}", back.1);
    ai.cancel().await.unwrap();
}

#[tokio::test]
async fn a_folder_without_a_project_gets_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = truce();
    command.arg("mcp").current_dir(dir.path());
    let output = command.stdin(Stdio::null()).output().await.unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "stdout is only for MCP");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("truce init"), "{error}");
}

/// Runs a program in `dir` and returns whether it worked and what it printed.
async fn run(mut command: Command, dir: &Path, args: &[&str]) -> (bool, String) {
    let command = command.args(args).current_dir(dir).stdin(Stdio::null());
    let output = command.output().await.unwrap();
    let text = [output.stdout, output.stderr].concat();
    (output.status.success(), String::from_utf8(text).unwrap())
}

async fn git(dir: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    command.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
    let (ok, text) = run(command, dir, args).await;
    assert!(ok, "git {args:?}: {text}");
}

async fn ok(dir: &Path, args: &[&str]) -> String {
    let (ok, text) = run(truce(), dir, args).await;
    assert!(ok, "truce {args:?}: {text}");
    text
}

async fn fails(dir: &Path, args: &[&str]) -> String {
    let (ok, text) = run(truce(), dir, args).await;
    assert!(!ok, "truce {args:?} should fail: {text}");
    text
}

#[tokio::test]
async fn a_team_can_set_up_and_check_its_work() {
    let dir = tempfile::tempdir().unwrap();
    let address = free_address();
    let (front, back) = (dir.path().join("my app"), dir.path().join("clone"));
    std::fs::create_dir_all(front.join("web")).unwrap();
    git(&front, &["init", "-q", "-b", "main"]).await;

    let init = [
        "init", "--hub", &address, "--as", "frontend", "--tool", "claude",
    ];
    let error = fails(&front, &init).await;
    assert!(error.contains("truce hub"), "{error}");
    assert!(!front.join("truce.toml").exists());
    // Also a broken contract must stop `init` before it creates a room.
    let _hub = start_hub(&address, dir.path());
    let contract = front.join("truce.contract.yaml");
    std::fs::write(&contract, "paths: [").unwrap();
    assert!(fails(&front, &init).await.contains("YAML"));
    std::fs::remove_file(&contract).unwrap();

    // From a subfolder: the files still go to the top of the repo.
    let mut printed = run(truce(), &front.join("web"), &init).await;
    for _ in 0..100 {
        if printed.0 {
            break;
        }
        sleep(Duration::from_millis(50)).await;
        printed = run(truce(), &front.join("web"), &init).await;
    }
    let printed = printed.1;
    let invite = printed
        .lines()
        .find(|l| l.contains("truce join"))
        .expect(&printed);
    let invite: Vec<&str> = invite.split_whitespace().skip(1).collect();
    let (room, token) = (invite[1], invite[3]);
    assert!(room.starts_with("my-app-"), "{room}");
    assert!(front.join(".mcp.json").exists() && front.join("CLAUDE.md").exists());
    assert!(fails(&front, &init).await.contains("already joined"));

    git(&front, &["add", "."]).await;
    git(&front, &["commit", "-qm", "start"]).await;
    git(dir.path(), &["clone", "-q", "my app", "clone"]).await;
    assert!(!back.join(".truce").exists(), "tokens stay out of git");
    let wrong = ["join", room, "--token", "wrong", "--as", "backend"];
    assert!(fails(&back, &wrong).await.contains("token is wrong"));
    let taken = ["join", room, "--token", token, "--as", "frontend"];
    assert!(fails(&back, &taken).await.contains("already taken"));
    // The hub's address comes from the committed truce.toml.
    let join = [
        "join", room, "--token", token, "--as", "backend", "--tool", "codex",
    ];
    let joined = ok(&back, &join).await;
    assert!(!joined.contains(token));
    assert!(back.join(".codex/config.toml").exists());

    let status = ok(&back, &["status"]).await;
    assert!(status.contains("contract version 1"), "{status}");
    assert!(status.contains("backend (codex, you)"), "{status}");
    assert!(status.contains("frontend (claude, offline)"), "{status}");

    let mut command = truce();
    command.arg("mcp").current_dir(&front);
    let ai = ().serve(TokioChildProcess::new(command).unwrap()).await.unwrap();
    let claim = serde_json::json!({ "patterns": ["web"] });
    assert!(call(&ai, "truce_claim", claim).await.0);
    let checked = ok(&back, &["check"]).await;
    assert!(checked.contains("only warnings"), "{checked}");
    std::fs::create_dir(back.join("web")).unwrap();
    std::fs::write(back.join("web/app.ts"), "").unwrap();
    let checked = fails(&back, &["check"]).await;
    assert!(checked.contains("error: web/app.ts: "), "{checked}");
    assert!(checked.contains("frontend claimed it"), "{checked}");
    ai.cancel().await.unwrap();
}

#[tokio::test]
async fn a_hub_with_a_create_key_explains_what_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let address = free_address();
    let key = "a-long-enough-key";
    let mut hub = truce();
    hub.args(["hub", "--listen", &address, "--database"])
        .arg(dir.path().join("hub.db"))
        .env("TRUCE_CREATE_KEY", key)
        .stderr(Stdio::null());
    let _hub = hub.spawn().unwrap();
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(&address).await.is_ok() {
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    let init = ["init", "--hub", &address, "--as", "frontend"];
    let error = fails(dir.path(), &init).await;
    assert!(error.contains("TRUCE_CREATE_KEY"), "{error}");
    let mut with_key = truce();
    with_key.env("TRUCE_CREATE_KEY", key);
    let (ok, text) = run(with_key, dir.path(), &init).await;
    assert!(ok, "{text}");
}
