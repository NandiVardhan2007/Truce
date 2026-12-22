//! Two AIs build a todo app without colliding. Run it with:
//!
//! ```text
//! cargo run -p truce-cli --example demo
//! ```
//!
//! The hub, the git clones, the two MCP servers and `truce check` are all real.
//! Only the AIs are scripted: this program makes the tool calls a "frontend" and
//! a "backend" AI would make. It stops with an error if any step goes wrong.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService,
    transport::TokioChildProcess,
};
use serde_json::{Value, json};
use tokio::{process::Command, time::sleep};

const SERVER_WITH_MISTAKES: &str = r#"const app = require("express")();
app.get("/todos", (req, res) => res.json(todos));
app.post("/todo", (req, res) => res.status(201).json(add(req.body)));
"#;
const SERVER: &str = r#"const app = require("express")();
app.get("/todos", (req, res) => res.json(todos));
app.post("/todos", (req, res) => res.status(201).json(add(req.body)));
"#;
const WEB: &str = r#"export const list = () => fetch("/todos").then((r) => r.json());
export const add = (title) =>
  fetch("/todos", { method: "POST", body: JSON.stringify({ title }) }).then((r) => r.json());
"#;

#[tokio::main]
async fn main() -> Result<()> {
    let truce = build_truce().await?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();

    println!("The two AIs are scripted. The hub, MCP servers, git and checks are real.");
    chapter("A hub, and a repo that both teammates clone");
    let address = free_address()?;
    let mut hub = Command::new(&truce)
        .args(["hub", "--listen", &address, "--database"])
        .arg(dir.join("hub.db"))
        .env_remove("TRUCE_CREATE_KEY")
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    wait_for(&address).await?;
    git(dir, &["init", "-q", "--bare", "-b", "main", "origin.git"]).await?;
    let web = Teammate::clone(&truce, dir, "frontend").await?;
    git(&web.repo, &["switch", "-q", "-c", "main"]).await?;
    let printed = web
        .truce(&[
            "init", "todo", "--hub", &address, "--as", "frontend", "--tool", "claude",
        ])
        .await?;
    web.truce(&["setup", "cursor"]).await?;
    web.commit("Start with Truce").await?;
    git(&web.repo, &["push", "-q", "-u", "origin", "main"]).await?;

    let invite = printed
        .lines()
        .find_map(|line| line.trim().strip_prefix("truce join "))
        .context("init printed no invitation")?;
    let mut invite = invite.split_whitespace();
    let (Some(room), Some("--token"), Some(token)) = (invite.next(), invite.next(), invite.next())
    else {
        bail!("can't read the invitation");
    };
    let api = Teammate::clone(&truce, dir, "backend").await?;
    api.truce(&[
        "join", room, "--token", token, "--as", "backend", "--tool", "cursor",
    ])
    .await?;
    say(
        "truce",
        &format!("frontend (Claude Code) and backend (Cursor) are in room {room}"),
    );
    for teammate in [&web, &api] {
        git(&teammate.repo, &["switch", "-q", "-c", teammate.name]).await?;
    }
    let (front, back) = (web.start_ai().await?, api.start_ai().await?);

    chapter("Each AI claims its part");
    front
        .call("truce_announce", json!({ "text": "Todo list page" }))
        .await?;
    back.call("truce_announce", json!({ "text": "Todo API" }))
        .await?;
    front
        .call("truce_claim", json!({ "patterns": ["web"] }))
        .await?;
    say("frontend", "claims web/");
    back.call("truce_claim", json!({ "patterns": ["api"] }))
        .await?;
    say("backend", "claims api/");
    let refused = back
        .refused("truce_claim", json!({ "patterns": ["web/index.html"] }))
        .await?;
    say(
        "backend",
        &format!("tries to claim web/index.html, but {refused}"),
    );

    chapter("They agree on the API before writing it");
    let first = front
        .call("truce_contract_propose", contract("integer"))
        .await?;
    say(
        "frontend",
        "proposes GET /todos, POST /todos and a Todo with a number as its id",
    );
    let status = back.until("proposals_awaiting_you", 1).await?;
    let id = &status["open_proposals"][0]["id"];
    ensure!(*id == first["proposal_id"], "backend sees another proposal");
    let reason = "ids are UUIDs, so make Todo.id a string";
    let answer = json!({ "proposal_id": id, "decision": "reject", "reason": reason });
    back.call("truce_contract_respond", answer).await?;
    say("backend", &format!("rejects it: {reason}"));

    front.read_inbox().await?;
    front
        .call("truce_contract_propose", contract("string"))
        .await?;
    say("frontend", "proposes it again with a string id");
    let status = back.until("proposals_awaiting_you", 1).await?;
    let id = &status["open_proposals"][0]["id"];
    let answer = json!({ "proposal_id": id, "decision": "accept" });
    let accepted = back.call("truce_contract_respond", answer).await?;
    ensure!(accepted["status"] == "accepted", "unexpected: {accepted}");
    say(
        "backend",
        &format!(
            "accepts: the contract is now version {}",
            accepted["contract_version"]
        ),
    );

    chapter("They talk while they work");
    front.read_inbox().await?;
    let question = "Does POST /todos return the new todo with its id? I need it for the list.";
    front
        .call("truce_send", json!({ "to": "backend", "body": question }))
        .await?;
    let asked = back.read_inbox().await?;
    let reply = json!({
        "to": "frontend",
        "body": "Yes, with status 201, as in the contract.",
        "reply_to": asked,
    });
    back.call("truce_send", reply).await?;
    front.read_inbox().await?;

    chapter("truce check catches two mistakes");
    for ai in [&front, &back] {
        ai.call("truce_contract_get", json!({ "write_file": true }))
            .await?;
    }
    write(&web.repo, "web/todos.js", WEB)?;
    write(&api.repo, "api/server.js", SERVER_WITH_MISTAKES)?;
    write(
        &api.repo,
        "web/todos.js",
        "// a quick fix in someone else's file\n",
    )?;
    let (passed, report) = api.check().await?;
    say("backend", "runs truce check:");
    show(&report);
    ensure!(!passed, "the check should fail");
    ensure!(
        report.contains("frontend claimed it"),
        "the claim was missed"
    );
    ensure!(
        report.contains("POST /todo isn't"),
        "the wrong route was missed"
    );
    say("backend", "fixes the route and leaves web/ alone");
    write(&api.repo, "api/server.js", SERVER)?;
    fs::remove_dir_all(api.repo.join("web"))?;

    chapter("Both pass, and the merge is clean");
    for teammate in [&web, &api] {
        let (passed, report) = teammate.check().await?;
        say(teammate.name, "runs truce check:");
        show(&report);
        ensure!(
            passed && report.trim() == "No conflicts.",
            "the check should pass"
        );
        teammate.commit("Todos").await?;
        git(&teammate.repo, &["push", "-q", "origin", teammate.name]).await?;
    }
    git(&web.repo, &["switch", "-q", "main"]).await?;
    git(&web.repo, &["fetch", "-q"]).await?;
    for branch in ["origin/frontend", "origin/backend"] {
        git(&web.repo, &["merge", "-q", "--no-edit", branch]).await?;
        say("git", &format!("merged {branch}"));
    }
    ensure!(fs::read_to_string(web.repo.join("api/server.js"))? == SERVER);
    ensure!(fs::read_to_string(web.repo.join("web/todos.js"))? == WEB);
    for ai in [front, back] {
        ai.call("truce_release", json!({})).await?;
        ai.server.cancel().await?;
    }
    println!("\nTwo AIs, one contract, no conflicts.");
    // Before the folder with its database goes away.
    hub.kill().await?;
    Ok(())
}

/// What the frontend AI proposes, with the given type for a todo's id.
fn contract(id_type: &str) -> Value {
    let todo = json!({ "$ref": "#/components/schemas/Todo" });
    let answer = |description: &str, schema: Value| {
        json!({
            "description": description,
            "content": { "application/json": { "schema": schema } },
        })
    };
    json!({
        "summary": "List and add todos",
        "changes": [
            { "target": "schema Todo", "value": {
                "type": "object",
                "required": ["id", "title", "done"],
                "properties": {
                    "id": { "type": id_type },
                    "title": { "type": "string" },
                    "done": { "type": "boolean" },
                },
            } },
            { "target": "GET /todos", "value": { "responses": {
                "200": answer("All todos", json!({ "type": "array", "items": todo })),
            } } },
            { "target": "POST /todos", "value": {
                "requestBody": { "content": { "application/json": { "schema": {
                    "type": "object",
                    "required": ["title"],
                    "properties": { "title": { "type": "string" } },
                } } } },
                "responses": { "201": answer("The new todo", todo) },
            } },
        ],
    })
}

/// A person with a clone of the repo.
struct Teammate {
    name: &'static str,
    repo: PathBuf,
    truce: PathBuf,
}

impl Teammate {
    async fn clone(truce: &Path, dir: &Path, name: &'static str) -> Result<Self> {
        git(dir, &["clone", "-q", "origin.git", name]).await?;
        Ok(Self {
            name,
            repo: dir.join(name),
            truce: truce.to_owned(),
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.truce);
        command.current_dir(&self.repo);
        command
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("TRUCE_CREATE_KEY");
        command
    }

    async fn truce(&self, args: &[&str]) -> Result<String> {
        run(self.command().args(args)).await
    }

    /// Runs `truce check` and returns whether it passed and what it printed.
    async fn check(&self) -> Result<(bool, String)> {
        let output = self.command().arg("check").output().await?;
        let report = String::from_utf8(output.stdout)?;
        ensure!(
            !report.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok((output.status.success(), report))
    }

    async fn commit(&self, message: &str) -> Result<()> {
        git(&self.repo, &["add", "."]).await?;
        git(&self.repo, &["commit", "-q", "-m", message]).await
    }

    /// Starts `truce mcp` in the clone, as an AI tool would.
    async fn start_ai(&self) -> Result<Ai> {
        let mut command = self.command();
        command.arg("mcp");
        let (process, _) = TokioChildProcess::builder(command)
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Ai {
            name: self.name,
            server: ().serve(process).await?,
        })
    }
}

/// A scripted AI, connected to its own MCP server.
struct Ai {
    name: &'static str,
    server: RunningService<RoleClient, ()>,
}

impl Ai {
    async fn result(&self, tool: &'static str, input: Value) -> Result<(bool, Value)> {
        let Value::Object(input) = input else {
            bail!("tool input must be an object");
        };
        let request = CallToolRequestParams::new(tool).with_arguments(input);
        let result = self.server.call_tool(request).await?;
        let body = result.structured_content.context("an empty result")?;
        Ok((result.is_error != Some(true), body))
    }

    async fn call(&self, tool: &'static str, input: Value) -> Result<Value> {
        let (ok, body) = self.result(tool, input).await?;
        ensure!(ok, "{} got an error from {tool}: {body}", self.name);
        Ok(body)
    }

    /// Makes a call that must be refused and returns the reason.
    async fn refused(&self, tool: &'static str, input: Value) -> Result<String> {
        let (ok, body) = self.result(tool, input).await?;
        ensure!(!ok, "{tool} should have been refused");
        Ok(body["error"].as_str().unwrap_or_default().to_owned())
    }

    /// Waits until a count in the status reaches `count`.
    async fn until(&self, field: &str, count: u64) -> Result<Value> {
        for _ in 0..100 {
            let status = self.call("truce_status", json!({})).await?;
            if status[field].as_u64() >= Some(count) {
                return Ok(status);
            }
            sleep(Duration::from_millis(50)).await;
        }
        bail!("{} waited too long for {field}", self.name)
    }

    /// Waits for messages, shows them and returns the last one's id.
    async fn read_inbox(&self) -> Result<Value> {
        self.until("unread_messages", 1).await?;
        let inbox = self.call("truce_inbox", json!({})).await?;
        let mut last = Value::Null;
        for message in inbox["messages"].as_array().into_iter().flatten() {
            let (from, body) = (message["from"].as_str(), message["body"].as_str());
            let text = format!(
                "reads from {}: {}",
                from.unwrap_or_default(),
                body.unwrap_or_default()
            );
            say(self.name, &text);
            last = message["id"].clone();
        }
        Ok(last)
    }
}

/// Builds the binary next to this example, because cargo doesn't do that for us.
async fn build_truce() -> Result<PathBuf> {
    let example = std::env::current_exe()?;
    let profile = example
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "examples"))
        .and_then(Path::parent)
        .context("run this with `cargo run -p truce-cli --example demo`")?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut build = Command::new(cargo);
    build
        .args(["build", "--quiet", "--bin", "truce", "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    if profile.ends_with("release") {
        build.arg("--release");
    }
    run(&mut build).await?;
    Ok(profile.join(format!("truce{}", std::env::consts::EXE_SUFFIX)))
}

fn free_address() -> Result<String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.to_string())
}

async fn wait_for(address: &str) -> Result<()> {
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(address).await.is_ok() {
            return Ok(());
        }
        sleep(Duration::from_millis(50)).await;
    }
    bail!("the hub didn't start")
}

async fn git(dir: &Path, args: &[&str]) -> Result<()> {
    // A made-up author, and no surprises from the user's own git settings.
    let settings = [
        "-c",
        "user.name=Demo",
        "-c",
        "user.email=demo@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.autocrlf=false",
    ];
    let mut command = Command::new("git");
    run(command.args(settings).args(args).current_dir(dir)).await?;
    Ok(())
}

async fn run(command: &mut Command) -> Result<String> {
    let output = command.stdin(Stdio::null()).output().await?;
    let error = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "a command failed: {error}");
    Ok(String::from_utf8(output.stdout)?)
}

fn write(repo: &Path, file: &str, text: &str) -> Result<()> {
    let path = repo.join(file);
    fs::create_dir_all(path.parent().context("no folder")?)?;
    Ok(fs::write(path, text)?)
}

fn chapter(title: &str) {
    println!("\n== {title} ==");
}

fn say(who: &str, what: &str) {
    println!("{who:>8} | {what}");
}

fn show(report: &str) {
    for line in report.lines() {
        say("", line);
    }
}
