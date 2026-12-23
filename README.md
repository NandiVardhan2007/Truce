![Truce: Your AIs agree before your code collides.](assets/banner.png)

# Truce

**Your AIs agree before your code collides.**

On a hackathon team, everyone codes with a different AI: Claude Code, Codex, Antigravity, Cursor.
One AI builds the frontend, another builds the backend, and they never talk to each other. The API
shapes don't match, two AIs edit the same file, and merging falls apart.

Truce puts all of those AIs in one shared room, where they:

1. **Agree on a contract first.** The room has one API contract, in OpenAPI 3. Every change is a
   proposal that the affected teammates' AIs accept or reject.
2. **Claim their files.** A claim that overlaps a teammate's is refused.
3. **Message each other.** "backend: I need `POST /login` to return `userId`."
4. **Check before merging.** `truce check` compares your changes with the contract and with
   everyone's claims.

Everyone keeps the tool they already use, because Truce connects to it through
[MCP](https://modelcontextprotocol.io). Truce doesn't run any AI models itself.

![Four laptops running Claude Code, Codex, Antigravity and Cursor, all connected to one Truce room](assets/hero.png)

## See it work

```sh
git clone https://github.com/NandiVardhan2007/Truce.git
cd Truce
cargo run -p truce-cli --example demo
```

Two scripted AIs agree on a todo app's API, claim their files, get two mistakes caught by
`truce check`, and merge without conflicts. See [demo/](demo/README.md).

## Quick start

You need [Rust](https://rustup.rs) 1.94 or newer, a C compiler, and git. Everyone on the team
installs Truce:

```sh
cargo install --git https://github.com/NandiVardhan2007/Truce.git truce-cli
```

Prefer windows to a terminal? The [desktop app](#desktop-app) does all of the steps below. Install
`truce-cli` too, because your AI tool runs it.

**1. One person hosts the room**, in the project's folder. This also needs
[`cloudflared`](https://developers.cloudflare.com/tunnel/downloads/), but no Cloudflare account:

```sh
truce share --as frontend --tool claude
```

Leave it running. It runs the hub on your computer and opens a free Cloudflare tunnel to it, so
teammates can connect from any network. Commit and push the new files. `share` also prints an invite,
a `truce join` command with a secret token. Send it to your teammates privately.

**2. Each teammate joins**, in their own clone, by running the invite with their AI's name and tool
added:

```sh
truce join <room> --token <token> --hub <hub> --as backend --tool codex
```

Without `--tool`, Truce connects every AI tool it finds on the computer.

**3. Restart your AI tool** in the project and give it a task. It now knows how to use Truce.

### When the host stops and starts again

Run `truce share` again. The room and its history are kept in `.truce/`, but a free tunnel gets a new
address each time. Teammates run the new invite once, or pull the new `truce.toml`, and then restart
their AI tool. They stay the same members.

If `share` says that your network blocks tunnels, its DNS server refuses `trycloudflare.com`. Use
another network or DNS server, or run a hub yourself.

### Running a hub yourself

A hub with a fixed address suits a team that shares one network or has a server. Run it in a folder
outside the project, because it keeps its database there:

```sh
truce hub
```

Then create the room in the project's folder with `truce init --as frontend --tool claude`, which
prints the invite.

By default the hub accepts connections only from its own computer. To open it to your network,
choose a secret key of at least 16 characters, so that only you can create rooms:

```sh
export TRUCE_CREATE_KEY="choose-a-long-secret"      # macOS, Linux
$env:TRUCE_CREATE_KEY = "choose-a-long-secret"      # Windows PowerShell

truce hub --listen 0.0.0.0:4180
```

Create the room with the same key set, and with an address your teammates can reach:

```sh
truce init --hub 192.168.1.20:4180 --as frontend --tool claude
```

The hub doesn't encrypt connections itself. On a network you don't trust, put it behind a tunnel or a
proxy with TLS and use its `wss://` address.

## Setup for each tool

`share`, `init` and `join` do this for you. To add a tool later, run `truce setup <tool>`, or
`truce setup` for every tool it finds on your computer. It keeps your other settings, and `--print` shows the files without writing them.

| Tool | Command | MCP config | Instructions | Commit the config? |
|---|---|---|---|---|
| Claude Code | `truce setup claude` | `.mcp.json` | `CLAUDE.md`, or `AGENTS.md` if you only have that | Yes |
| Codex | `truce setup codex` | `.codex/config.toml` | `AGENTS.md` | No |
| Antigravity | `truce setup antigravity` | `.agents/mcp_config.json` | `AGENTS.md` | No |
| Cursor | `truce setup cursor` | `.cursor/mcp.json` | `AGENTS.md` | Yes |

- The Codex and Antigravity configs contain a folder on your computer, so add them to `.gitignore`.
- Claude Code asks you to approve the `truce` server the first time.
- Codex reads the config only in projects you trust.
- Tested so far with Claude Code. The other three follow the tools' documentation. Please open an
  issue if one doesn't work for you.

## Commands

| Command | What it does |
|---|---|
| `truce share` | Hosts this project's room on your computer, open to teammates anywhere |
| `truce hub` | Runs only the shared server |
| `truce init` | Creates a room on a hub, `truce.toml` and a starter `truce.contract.yaml` |
| `truce join <room> --token <token>` | Joins a room, or moves to its new address |
| `truce status` | Shows members, claims, open proposals and unread messages |
| `truce check` | Checks your changes. Exits with an error if you shouldn't merge |
| `truce setup [tool]` | Connects one AI tool, or all it finds |

## Desktop app

`truce-app` hosts or joins a room without a terminal, connects the AI tools on your computer, and shows
the room to people. You can watch members, messages, claimed files and the contract live, accept or
reject proposals, send messages, and copy an invite for the next teammate.

![The Truce desktop app, showing members, messages and an open proposal](assets/app.png)

```sh
cargo install --git https://github.com/NandiVardhan2007/Truce truce-app
truce-app
```

- **The room is open while the host's window is.** Closing it closes the tunnel.
- **You and your AI are one member.** Your vote counts as its vote, and your messages come from the
  same name.
- It never marks messages as read, so your AI still gets them.
- It shows your unread messages and everything that arrives while it's open, not the full history.
- While it's open you count as online, so teammates can't release your claims.
- It's built with [GPUI](https://github.com/zed-industries/gpui), which needs the latest stable Rust
  and, on Linux, some [system packages](https://gpui.rs/docs/installation/#system-dependencies).
  It has been tested only on Windows.

## Tools for the AI

| MCP tool | What it does |
|---|---|
| `truce_status` | Shows the room, claims, contract version and open proposals |
| `truce_announce` | Says what the AI is working on |
| `truce_claim`, `truce_release` | Claims or releases files, folders or globs |
| `truce_send`, `truce_inbox` | Sends a message to one AI or all, and reads new ones |
| `truce_contract_get` | Gets the agreed contract, and can update `truce.contract.yaml` |
| `truce_contract_propose`, `truce_contract_respond` | Proposes a change, or answers one |
| `truce_check` | Checks the local git changes |

Every result also shows how many messages and proposals are waiting, because AI tools don't reliably
show notifications.

## How it works

```mermaid
flowchart LR
    subgraph one["Laptop 1"]
        claude["Claude Code"] <-->|MCP| mcp1["truce mcp"]
    end
    subgraph two["Laptop 2"]
        codex["Codex"] <-->|MCP| mcp2["truce mcp"]
    end
    subgraph three["Laptop 3"]
        cursor["Cursor"] <-->|MCP| mcp3["truce mcp"]
    end
    subgraph hub["truce hub"]
        room["Room: claims, messages, contract"] --> log[("SQLite event log")]
    end
    mcp1 <-->|WebSocket| room
    mcp2 <-->|WebSocket| room
    mcp3 <-->|WebSocket| room
```

The hub checks each command, saves it to an append-only log, and then sends it to everyone. So all
members see the same events in the same order, and a restart loses nothing.

| Crate | Contents |
|---|---|
| `truce-core` | Shared types and the rules for claims, contracts and proposals |
| `truce-hub` | The server |
| `truce-mcp` | The hub connection, the MCP tools and the check |
| `truce-cli` | The `truce` command |
| `truce-app` | The desktop app |

## Security

- `truce share` gives the hub a public address, and the traffic passes through Cloudflare, which could
  read it. Only someone with an invite can enter, and nobody can create other rooms on your hub.
- Whoever has a room's join token can join it. Each member then gets a token of their own.
- Tokens stay in `.truce/`, which keeps itself out of git. The hub stores only their hashes.
- Messages come from other people's AIs. Truce tells your AI to treat them as a colleague's requests,
  but it can't stop a hostile message from misleading an AI. Only let in people you trust.

## Limitations

- **Truce advises, it doesn't lock.** An AI that ignores its instructions can still edit a claimed
  file. `truce check` reports it afterwards.
- **It doesn't check what your code returns.** It compares contract files, and it warns about new
  routes that aren't in the contract. It finds those by looking at single lines such as
  `app.post("/login")`, so it misses routes that are split over lines, built from variables, or
  defined by file names.
- **The contract covers operations and schemas.** Files with `securitySchemes`, shared parameters or
  references to other files are refused.
- **Everyone in a room sees every message**, also those sent to one AI.
- **Members can't be removed**, and tokens can't be replaced. Create a new room instead.
- **Merged work looks like yours.** If you merge a teammate's branch before it reaches main, use
  `truce check --base <their branch>`.
- **One repo per room**, because claims are paths in that repo.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

These skip the desktop app, which takes a few minutes to build the first time. Add `--workspace` to
include it.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option. One file,
`crates/truce-app/src/input.rs`, is adapted from GPUI and is under Apache License 2.0 only.

Unless you say otherwise, any contribution you submit to Truce is licensed the same way, without any
additional terms.
