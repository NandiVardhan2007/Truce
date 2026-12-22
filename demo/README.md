# Demo: a todo app built by two AIs

```sh
cargo run -p truce-cli --example demo
```

You need Rust and git. The demo works in a temporary folder, uses a free local port, and cleans up
after itself.

[`demo.rs`](demo.rs) starts a hub, clones a repo twice, and starts one `truce mcp` server in each
clone. A "frontend" and a "backend" AI then:

1. claim `web/` and `api/`, and see a claim on the other's files refused
2. agree on the API: the backend rejects the first proposal and accepts the second
3. ask and answer a question
4. have `truce check` catch an edit in the other's folder and a route that isn't in the contract
5. fix both, pass `truce check`, and merge without conflicts

The AIs are scripted, so the demo needs no accounts and always tells the same story. Everything else
is real, and the demo stops with an error if any step goes wrong.

## With real AIs

Use two clones of the same repo, on one computer or two.

1. Start the hub: `truce hub`
2. In the first clone: `truce init --as frontend --tool claude`, then commit and push the new files.
3. In the second clone, pull, then run the `truce join` command that `init` printed, with
   `--as backend --tool codex` added.
4. Open each clone in its AI tool and give both the same goal, for example:

   > We are building a todo app: list, add and complete todos. You are the frontend and own `web/`.
   > The backend AI owns `api/`. Agree on the API with it through Truce before you write code.
