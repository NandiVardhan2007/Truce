//! Runs the real binary the way an AI tool does.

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
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = free.local_addr().unwrap().to_string();
    drop(free);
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
