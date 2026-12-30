# agent-drivers

Drivers that launch Claude Code, Antigravity (agy) and a local OpenAI-compatible model behind one connection contract, and wire their sessions, tools and permission gate. Consumer apps depend on a git tag.

The cargo workspace is `rust/`; run every cargo command there. All crates share one version. Everything async runs on one thread (`jskit::rt`): state is `Rc`/`RefCell`, never `Send`.

## Layout (`rust/crates/`)

Folder names below; each crate's package is `agent-drivers-<name>` (`jskit` → `agent-drivers-jskit`, `agent-core` → `agent-drivers-core`) and keeps its short name in code through `[lib]`. A new crate needs both.

- `agent-drivers` — the public entry. Anything a consumer needs is re-exported here; the other crates are private parts, except that a UI may use `agent-protocol` alone.
- `agent-protocol` — the agent protocol shared with UIs (`update.rs`, `history.rs`, `session_panel.rs`, ...), the translator seam (`i18n.rs`) and the translations keyed by the English text (`locales/ko.json`). Builds for wasm with `jskit` and `zodlite`.
- `agent-claude`, `agent-agy`, `agent-local` — one crate per agent (`AgentKind`). Only these know an agent's wire format, tool names and fields.
- `agent-core` — the `AgentConnection`, agent, gate and tool contracts, and the child process. `agent-session` — `AgentSession`, the single owner of a live connection, with one-shot headless runs, gate hooks, the MCP endpoint, the model catalog and versions.
- `agent-drivers/src/coverage/` — the ledger of every CLI wire feature and how each driver handles it (`claude.rs`, `agy.rs`); the wire census JSON is in `agent-session/coverage/`. Rows marked `hosted(status, note)` are implemented by the consuming app and carry no path; the app keeps the places in its own rows and checks them with `hosted_problems` (`ledger.rs`).
- `agent-drivers/examples/census.rs` — compares installed CLIs with the census. `testing` feature — fakes for consumers' tests.
- `jskit` (JS semantics and the event loop), `httpkit` (HTTP server, fetch, WebSocket), `zodlite` (tool schemas) — helpers that know nothing about agents.

## Consumer boundary

Dependencies point one way: an app depends on these crates, never the reverse, so any app can use them. Never write a consumer's name, CLI, env variable, file path, MCP server or skill name into code, prompts, ledger notes or tests (tests use neutral names such as `acme`). App-specific values come in through seams:

- `set_app_name` (`agent-core/src/app_name.rs`) — Claude's client app env, agy and MCP `clientInfo`, the agy gate hook key and the agy plugin mark.
- `gate_command` on `wire_session` (`agent-session/src/wiring.rs`) and `HeadlessRunner` — the shell command an agent runs for the gate hook, per agent kind.
- `hosted(status, note)` ledger rows — the app lists where it implements them and checks with `hosted_problems`.

## Rules the tests enforce

`agent-session/tests/architecture.rs` fails on these. Fix the design instead of working around the check.

- A crate's sources embed only files from its own folder, so it can be packaged; dependencies come from `[workspace.dependencies]`.
- Never use the Claude Agent SDK or launch `claude -p`; Claude runs as the interactive CLI over its stream-json wire.
- An agent's wire code stays in its crate; driver crates never depend on each other, and only the facade depends on them (the fakes in `agent-session` aside). Code outside the driver crates never branches on an agent's name or mentions agent tool or field names.
- Only `agent-session/src/agent_session.rs` calls a definition's `connect`.
- Run-result envelopes keep the `AgentRunResult` shape (`agent-session/src/agent_runner.rs`).
- `agent-drivers/tests/coverage.rs` fails when a census item has no ledger row or a row points at a missing file or token, and `agent-drivers/tests/i18n.rs` fails on a missing, unused or mismatched catalog entry.

## i18n

Messages go through `t!("English text")` (`tc!` with a context), called at call time, never in a static. The default translator returns English; a host injects its own with `set_translator` and merges `KO_CATALOG` into its catalog. Session tests run in Korean (`agent-session/tests/support/mod.rs`).

## Commands

- Check before committing: `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.
- Census after a CLI update: `cargo run -p agent-drivers --example census`, then the same with `-- --write`, and fill the new ledger rows.
- Release: bump the versions in `rust/Cargo.toml`, commit with `Cargo.lock`, tag `v<version>` and push the tag. `.github/workflows/publish.yml` publishes to crates.io only when started by hand on a tag.
- Developing together with a consumer app: point the app's dependencies at this folder with `path`, then release and pin the new version there.

## Conventions

- Agent prompts, logs and test names are Korean.
- No code comments; names carry the meaning. `///` is only for a public item whose behaviour its signature cannot show.
