# agent-drivers

[![ci](https://github.com/ParkJin0318/agent-drivers/actions/workflows/ci.yml/badge.svg)](https://github.com/ParkJin0318/agent-drivers/actions/workflows/ci.yml)
[![license](https://img.shields.io/github/license/ParkJin0318/agent-drivers)](LICENSE)

Drive Claude Code, Antigravity and a local OpenAI-compatible model from your own app through one session API.

`agent-drivers` launches each coding agent, speaks its wire protocol, and hands you the same events, permission requests and tool calls no matter which agent is on the other end. Your app owns the UI and the decisions; the drivers own the processes and the protocols.

## Features

- **One session API for three agents.** `AgentSession` opens, resumes and forks conversations, streams updates, queues prompts and shuts the process down the same way for every agent.
- **Permission gate.** Judge every tool call before it runs: let it through, ask the user, or deny it with a reason the agent reads.
- **Your tools as MCP servers.** Define tools with a typed input schema and the drivers serve them to the agent over streamable HTTP, scoped and token-protected per session.
- **One-shot runs.** `HeadlessRunner` runs a single prompt to completion and can return structured output validated against a JSON schema.
- **History and usage.** Search past sessions, read transcripts and token ledgers, and probe plan usage for each agent.
- **Wire coverage ledger.** Every CLI wire feature is recorded with how the driver handles it, and a census reports what changed when a CLI updates.
- **Test fakes.** `FakeAgent` and MCP call helpers let you test your app without launching a real agent.
- **No Agent SDK.** Claude Code runs as the interactive CLI over its stream-json wire, so sessions behave the way they do in the terminal.

## Supported agents

| Agent | Kind | How it connects | Tested with |
|---|---|---|---|
| [Claude Code](https://claude.com/claude-code) | `AgentKind::Claude` | `claude` CLI over stream-json on stdio | CLI 2.1.332 |
| [Antigravity](https://antigravity.google) | `AgentKind::Agy` | `agy acp` over stdio, plus its conversation database for history | CLI 1.5.17 |
| Local model | `AgentKind::Local` | Any OpenAI-compatible server (default `http://127.0.0.1:8181/v1`); the driver runs the tool loop, tool search and skills itself | llama.cpp b13145 |

`TESTED_VERSIONS` holds these values, and `AgentSession::version` tells you when the running CLI drifts from them.

## Requirements

- Rust 1.100 or later (edition 2024) and a Unix system.
- The agents you want to drive, installed and signed in: `claude`, `agy`, or a local model server such as `llama-server`.

## Installation

Take a tag from this repository:

```sh
cargo add agent-drivers --git https://github.com/ParkJin0318/agent-drivers --tag v0.3.0
```

The crates that appear in the API come along as `agent_drivers::jskit` (the event loop, errors and JSON), `agent_drivers::httpkit` (HTTP) and `agent_drivers::zodlite` (schemas).

## Quick start

Open a Claude Code session, stream its reply and close it.

```rust
use agent_drivers::jskit::{Result, rt};
use agent_drivers::*;

fn main() -> Result<()> {
    rt::run(async {
        set_app_name("my-app")?;

        let agents = create_agents(AgentsOptions {
            agy: AgyAgentOptions { workspace: "/tmp/my-app/agy-workspace".into(), ..Default::default() },
            ..Default::default()
        });

        let cwd = std::env::current_dir()?.display().to_string();
        let mut spec = AgentSessionSpec::new(AgentKind::Claude, cwd, "/opt/homebrew/bin/claude");
        spec.env = std::env::vars().collect();

        let mut init = AgentSessionInit::new("demo", agents.get(AgentKind::Claude)?, spec);
        init.preferences = Some(SessionPreferences { model: Some("sonnet".into()), ..Default::default() });
        let session = AgentSession::new(init);

        session.listen(|event| {
            if let SessionEvent::Update { update: SessionUpdate::AgentText { text, .. } } = event {
                print!("{text}");
            }
        });

        session.start()?;
        let result = session.prompt(PromptInput::text("What does this repository do?")).await?;
        println!("\n[{}]", result.stop_reason);
        session.close(SessionClose::default()).await;
        Ok(())
    })
}
```

Switch the `AgentKind` and the executable to drive Antigravity or a local model; the rest of the code stays the same.

Everything runs on one thread: `rt::run` starts the event loop, and a session, its listeners and your tools live on it as `Rc` values. Keep a session on the thread that made it and use channels to reach it from others.

## Permissions

When the agent wants to run a tool that needs approval, the session emits a `Permission` event. Answer it with `respond`:

```rust
let answering = std::rc::Rc::downgrade(&session);
session.listen(move |event| {
    let SessionEvent::Permission { request_id, request } = event else { return };
    let decision = match option_of(&request.options, PermissionWant::Allow) {
        Some(allow) => PermissionDecision::Selected { option_id: allow.option_id.clone(), feedback: None },
        None => PermissionDecision::Cancelled,
    };
    if let Some(session) = answering.upgrade() {
        session.respond(request_id, decision);
    }
});
```

To decide without a UI, set a `policy` when you create the session instead. This one allows reads and rejects everything else:

```rust
init.policy = SessionPolicy {
    permission: Some(Rc::new(|request| {
        let want = if request.kind == Some(ToolKind::Read) { PermissionWant::Allow } else { PermissionWant::Reject };
        let decision = match option_of(&request.options, want) {
            Some(option) => PermissionDecision::Selected { option_id: option.option_id.clone(), feedback: None },
            None => PermissionDecision::Cancelled,
        };
        rt::ready(Ok(decision))
    })),
    elicitation: Some(Rc::new(|_| rt::ready(Ok(value!({ "action": "decline" }))))),
};
```

## Tools and the gate

Give the agent your own tools, and judge every tool call before it runs.

```rust
use agent_drivers::httpkit::{Address, bind, handler};
use agent_drivers::zodlite::{shape, string};

#[derive(serde::Deserialize)]
struct Forecast {
    city: String,
}

let endpoints = McpHttpEndpoints::shared();
let serving = endpoints.clone();
let server = bind(Address::loopback(0), handler(move |request| {
    let endpoints = serving.clone();
    async move { endpoints.handle(request).await }
}))?;
let port = server.port();
endpoints.configure(move || Some(format!("http://127.0.0.1:{port}")));

let forecast = tool("forecast", "Returns tomorrow's forecast for a city.", shape! { "city": string() }, |Forecast { city }| async move {
    Ok(tool_text(format!("Sunny in {city}.")))
});

let gate = GateEntry::new(|call| (call.tool_name == "Bash").then(|| GateDecision::ask("Shell commands need a look first.")));
let mut input = SessionWiringInput::new("demo", gate);
input.servers = vec![create_tool_server("weather", vec![forecast])];
let wiring = wire_session(input);

spec.mcp_servers = wiring.spec.mcp_servers.clone();
spec.gate = Some(wiring.spec.gate.clone());
let session = AgentSession::new(AgentSessionInit::new("demo", agents.get(AgentKind::Claude)?, spec));
// ...
wiring.release();
```

A gate decision of `None` lets the call through, `ask` turns it into a permission request, and `deny` refuses it with a reason the agent reads. Claude Code and the local model call the gate in-process. Antigravity calls it through a shell hook, so set `gate_command` on the wiring input and on the spec, and answer the hook's payload with `GateHooks::shared().answer(key, agents.get(AgentKind::Agy)?.gate(), &payload)`.

## One-shot runs

`HeadlessRunner` runs one prompt in a fresh session and returns the reply. Give it an `output_schema` and the agent submits its answer through a tool, which the runner validates before returning it.

```rust
let runner = HeadlessRunner::new(HeadlessRunnerInit::new(agents));

let schema = value!({ "type": "object", "properties": { "names": { "type": "array" } }, "required": ["names"] });
let result = runner
    .run(AgentRunRequest {
        run_id: "names-1".into(),
        executable: "claude".into(),
        timeout: 120.0,
        plan: AgentRunPlan {
            prompt: "Suggest three names for a library that drives coding agents.".into(),
            model: "haiku".into(),
            builtin_tools: Some(Vec::new()),
            output_schema: schema.as_object().cloned(),
            ..Default::default()
        },
        ..Default::default()
    })
    .await?;

if let Some(failure) = result.failure {
    bail!("{failure}");
}
println!("{:?}", result.structured);
```

An empty `builtin_tools` turns off the agent's built-in tools, so the only thing it can do is submit. Structured output goes through the MCP endpoint from the previous section, so configure `McpHttpEndpoints` first.

## Crates and features

| Path | Contents |
|---|---|
| `agent_drivers` | Agent definitions, `AgentSession`, `HeadlessRunner`, the gate, tool servers, model catalog |
| `agent_drivers::protocol` | Protocol types and pure helpers shared with UIs (`update`, `history`, `session_panel`, ...) and the translator seam (`i18n`). Its crate, `agent-drivers-protocol`, also builds for `wasm32-unknown-unknown`. |
| `agent_drivers::testing` | `FakeAgent`, fake Antigravity conversations, MCP call helpers. Behind the `testing` feature. |
| `agent_drivers::coverage` | The wire coverage ledgers and `hosted_problems` |

The other crates under `rust/crates` are parts of this one and may change in any release.

## Integrating with your app

The drivers never know which app uses them. App-specific values come in through a few seams:

| Seam | What it sets |
|---|---|
| `set_app_name("my-app")` | Claude's client app env, the MCP and Antigravity `clientInfo`, the Antigravity gate hook key and plugin mark. Call it once at startup and keep the name stable; changing it makes earlier Antigravity plugin installs look foreign. |
| `gate_command` on `SessionWiringInput` and `HeadlessRunnerInit` | The shell command an agent runs for the gate hook, per agent kind. |
| `hosted_problems(...)` from `coverage` | Checks the ledger rows marked `hosted`, which your app implements, against the files your app lists for them. |

## Localization

Messages are keyed by their English text and translated at call time, so a translator set at startup applies to every message after it. English is the default. Korean ships with the crate:

```rust
use agent_drivers::protocol::i18n::{CatalogTranslator, KO_CATALOG, set_translator};

let catalog = serde_json::from_str(KO_CATALOG)?;
set_translator(std::sync::Arc::new(CatalogTranslator::new("ko-KR", catalog)));
```

If your app has its own i18n system, implement `Translator` (`translate` and `intl_locale`) and merge the crate's catalog into yours.

## Testing your app

`FakeAgent` implements the connection contract in memory. Turn on the `testing` feature for your tests, script what the agent does on each prompt and pass it as the session's `connection`:

```rust
use agent_drivers::testing::{FakeAgent, FakeAgentInit};

let fake = FakeAgent::new(FakeAgentInit { spec: Some(spec.clone()), ..Default::default() });
fake.set_script(|agent, input| async move {
    agent.say(&input.session_id, "Hello from a fake agent.");
    Ok(None)
});

let mut init = AgentSessionInit::new("test", agents.get(AgentKind::Claude)?, spec);
init.connection = Some(fake);
let session = AgentSession::new(init);
```

## Development

The workspace lives in `rust/`; run these there.

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The tests also guard the architecture (`crates/agent-session/tests/architecture.rs`): agent wire code stays in its own crate, the drivers never depend on each other, and nothing outside a driver crate mentions an agent's tool names. Fix the design rather than the check.

### Updating for a new CLI release

```sh
cargo run -p agent-drivers --example census
cargo run -p agent-drivers --example census -- --write
```

`census` compares the installed Claude Code and Antigravity CLIs with the recorded wire census in `crates/agent-session/coverage/*-wire.json`. After `--write`, add a ledger row in `crates/agent-drivers/src/coverage/claude.rs` or `agy.rs` for every new item; `crates/agent-drivers/tests/coverage.rs` fails until each one is covered.

### Translations

Wrap user-facing text in `t!("English text")` and add the Korean entry to `crates/agent-protocol/locales/ko.json`. `crates/agent-drivers/tests/i18n.rs` fails on missing, unused or mismatched entries, and the test suite runs with the Korean catalog loaded.

## Contributing

Issues and pull requests are welcome. Before opening a pull request, run the three commands above. For a change that follows a CLI update, include the census diff and the ledger rows it needs.

## Releasing

Bump `version` in `rust/Cargo.toml` (`[workspace.package]` and the crates in `[workspace.dependencies]`), commit with the changed `Cargo.lock`, then tag and push:

```sh
git tag v0.3.0
git push origin v0.3.0
```

Consumers pin the tag. Pushing it publishes nothing: the [publish workflow](.github/workflows/publish.yml) for crates.io runs only when started by hand on a tag.

## License

[MIT](LICENSE)
