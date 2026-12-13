# agent-drivers

[![npm](https://img.shields.io/npm/v/@parkjin/agent-drivers)](https://www.npmjs.com/package/@parkjin/agent-drivers)
[![ci](https://github.com/ParkJin0318/agent-drivers/actions/workflows/ci.yml/badge.svg)](https://github.com/ParkJin0318/agent-drivers/actions/workflows/ci.yml)
[![license](https://img.shields.io/npm/l/@parkjin/agent-drivers)](LICENSE)

Drive Claude Code, Antigravity and a local OpenAI-compatible model from your own app through one session API.

`agent-drivers` launches each coding agent, speaks its wire protocol, and hands you the same events, permission requests and tool calls no matter which agent is on the other end. Your app owns the UI and the decisions; the drivers own the processes and the protocols.

## Features

- **One session API for three agents.** `AgentSession` opens, resumes and forks conversations, streams updates, queues prompts and shuts the process down the same way for every agent.
- **Permission gate.** Judge every tool call before it runs: let it through, ask the user, or deny it with a reason the agent reads.
- **Your tools as MCP servers.** Define tools with a zod schema and the drivers serve them to the agent over streamable HTTP, scoped and token-protected per session.
- **One-shot runs.** `HeadlessRunner` runs a single prompt to completion and can return structured output validated against a JSON schema.
- **History and usage.** Search past sessions, read transcripts and token ledgers, and probe plan usage for each agent.
- **Wire coverage ledger.** Every CLI wire feature is recorded with how the driver handles it, and a census script reports what changed when a CLI updates.
- **Test fakes.** `FakeAgent` and MCP call helpers let you test your app without launching a real agent.
- **No Agent SDK.** Claude Code runs as the interactive CLI over its stream-json wire, so sessions behave the way they do in the terminal.

## Supported agents

| Agent | Kind | How it connects | Tested with |
|---|---|---|---|
| [Claude Code](https://claude.com/claude-code) | `claude` | `claude` CLI over stream-json on stdio | CLI 2.1.332 |
| [Antigravity](https://antigravity.google) | `agy` | `agy acp` over stdio, plus its conversation database for history | CLI 1.5.17 |
| Local model | `local` | Any OpenAI-compatible server (default `http://127.0.0.1:8181/v1`); the driver runs the tool loop, tool search and skills itself | llama.cpp b13145 |

`TESTED_VERSIONS` exports these values, and `AgentSession.version` tells you when the running CLI drifts from them.

## Requirements

- [Bun](https://bun.sh) 1.3 or later. The package ships TypeScript source with no build step, and its `exports` point at `.ts` files.
- [zod](https://zod.dev) 4 as a peer dependency.
- The agents you want to drive, installed and signed in: `claude`, `agy`, or a local model server such as `llama-server`.

## Installation

```sh
bun add @parkjin/agent-drivers zod
```

## Quick start

Open a Claude Code session, stream its reply and close it.

```ts
import { AgentSession, createAgents, setAppName, type AgentSessionSpec } from "@parkjin/agent-drivers";

setAppName("my-app");

const agents = createAgents({ agy: { workspace: "/tmp/my-app/agy-workspace" } });

const spec: AgentSessionSpec = {
  agent: "claude",
  cwd: process.cwd(),
  env: process.env as Record<string, string>,
  executable: Bun.which("claude")!,
  packs: [],
  mcpServers: [],
  additionalDirectories: [],
};

const session = new AgentSession({
  id: "demo",
  agent: agents.get("claude"),
  spec,
  preferences: { model: "sonnet" },
});

session.listen((event) => {
  if (event.kind === "update" && event.update.kind === "agentText") process.stdout.write(event.update.text);
});

session.start();
const result = await session.prompt({ text: "What does this repository do?", images: [], files: [] });
console.log(`\n[${result.stopReason}]`);
await session.close();
```

Switch `agent` and `executable` to drive Antigravity or a local model; the rest of the code stays the same.

## Permissions

When the agent wants to run a tool that needs approval, the session emits a `permission` event. Answer it with `respond`:

```ts
import { optionOf } from "@parkjin/agent-drivers/protocol/agent-protocol";

session.listen((event) => {
  if (event.kind !== "permission") return;
  const allow = optionOf(event.request.options, "allow");
  session.respond(event.requestID, allow === undefined ? { kind: "cancelled" } : { kind: "selected", optionId: allow.optionId });
});
```

To decide without a UI, pass a `policy` when you create the session instead. This one allows reads and rejects everything else:

```ts
new AgentSession({
  id: "ci",
  agent: agents.get("claude"),
  spec,
  policy: {
    permission: (request) => {
      const option = optionOf(request.options, request.kind === "read" ? "allow" : "reject");
      return option === undefined ? { kind: "cancelled" } : { kind: "selected", optionId: option.optionId };
    },
    elicitation: () => ({ action: "decline" }),
  },
});
```

## Tools and the gate

Give the agent your own tools, and judge every tool call before it runs.

```ts
import { z } from "zod";
import { AgentSession, McpHttpEndpoints, createToolServer, tool, toolText, wireSession } from "@parkjin/agent-drivers";

const endpoints = McpHttpEndpoints.shared;
const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: (request) => endpoints.handle(request) });
endpoints.configure(() => `http://127.0.0.1:${server.port}`);

const weather = createToolServer({
  name: "weather",
  tools: [
    tool("forecast", "Returns tomorrow's forecast for a city.", { city: z.string() }, async ({ city }) => toolText(`Sunny in ${city}.`)),
  ],
});

const wiring = wireSession({
  key: "demo",
  servers: [weather],
  gate: {
    judge: (call) => (call.toolName === "Bash" ? { kind: "ask", reason: "Shell commands need a look first." } : undefined),
  },
});

const session = new AgentSession({ id: "demo", agent: agents.get("claude"), spec: { ...spec, ...wiring.spec } });
// ...
wiring.release();
```

A gate decision of `undefined` lets the call through, `ask` turns it into a permission request, and `deny` refuses it with a reason the agent reads. Claude Code and the local model call the gate in-process. Antigravity calls it through a shell hook, so pass `gateCommand` to `wireSession` and answer the hook's payload with `GateHooks.shared.answer(key, "agy", payload)`.

## One-shot runs

`HeadlessRunner` runs one prompt in a fresh session and returns the reply. Give it an `outputSchema` and the agent submits its answer through a tool, which the runner validates before returning it.

```ts
import { HeadlessRunner } from "@parkjin/agent-drivers";

const runner = new HeadlessRunner({ agents });

const result = await runner.run({
  runID: "names-1",
  executable: "claude",
  timeout: 120,
  plan: {
    prompt: "Suggest three names for a library that drives coding agents.",
    model: "haiku",
    pluginDirs: [],
    addDirs: [],
    builtinTools: [],
    outputSchema: { type: "object", properties: { names: { type: "array" } }, required: ["names"] },
  },
});

if (result.failure !== undefined) throw new Error(result.failure);
console.log(result.structured?.names);
```

`builtinTools: []` turns off the agent's built-in tools, so the only thing it can do is submit. Structured output goes through the MCP endpoint from the previous section, so configure `McpHttpEndpoints` first.

## Package entry points

| Import path | Contents |
|---|---|
| `@parkjin/agent-drivers` | Agent definitions, `AgentSession`, `HeadlessRunner`, the gate, tool servers, model catalog |
| `@parkjin/agent-drivers/protocol/<name>` | Protocol types and pure helpers shared with UIs (`agent-protocol`, `history`, `session-panel`, ...) and the translator seam (`i18n`). Safe to import from browser code. |
| `@parkjin/agent-drivers/testing` | `FakeAgent`, fake Antigravity conversations, MCP call helpers |
| `@parkjin/agent-drivers/coverage` | The wire coverage ledgers and `hostedProblems` |
| `@parkjin/agent-drivers/locales/<locale>.json` | Message catalogs |

Other paths are private and may change in any release.

## Integrating with your app

The drivers never know which app uses them. App-specific values come in through a few seams:

| Seam | What it sets |
|---|---|
| `setAppName("my-app")` | Claude's client app env, the MCP and Antigravity `clientInfo`, the Antigravity gate hook key and plugin mark. Call it once at startup and keep the name stable; changing it makes earlier Antigravity plugin installs look foreign. |
| `gateCommand` on `wireSession` and `HeadlessRunner` | The shell command an agent runs for the gate hook, per agent kind. |
| `hostedProblems(...)` from `/coverage` | Checks the ledger rows marked `hosted`, which your app implements, against the files your app lists for them. |

## Localization

Messages are keyed by their English text and translated at call time, so a translator set at startup applies to every message after it. English is the default. Korean ships with the package:

```ts
import { catalogTranslator, setTranslator } from "@parkjin/agent-drivers/protocol/i18n";
import ko from "@parkjin/agent-drivers/locales/ko.json";

setTranslator(catalogTranslator("ko-KR", ko));
```

If your app has its own i18n system, implement `Translator` (`t` and `intlLocale`) and merge the package catalog into yours.

## Testing your app

`FakeAgent` implements the connection contract in memory. Script what the agent does on each prompt and pass it as the session's `connection`:

```ts
import { AgentSession } from "@parkjin/agent-drivers";
import { FakeAgent } from "@parkjin/agent-drivers/testing";

const fake = new FakeAgent({ spec });
fake.script = (agent, { sessionID }) => agent.say(sessionID, "Hello from a fake agent.");

const session = new AgentSession({ id: "test", agent: agents.get("claude"), spec, connection: fake });
```

## Development

```sh
bun install
bun run typecheck && bun test
```

The tests also guard the architecture (`tests/architecture.test.ts`): agent wire code stays in its own folder, only `zod`, `node:*` and `bun` are imported, and nothing outside a kind folder mentions an agent's tool names. Fix the design rather than the check.

### Updating for a new CLI release

```sh
bun run census
bun run census -- --write
```

`census` compares the installed Claude Code and Antigravity CLIs with the recorded wire census in `coverage/*-wire.json`. After `--write`, add a ledger row in `coverage/claude.ts` or `coverage/agy.ts` for every new item; `tests/coverage.test.ts` fails until each one is covered.

### Translations

Wrap user-facing text in `t("English text")` at call time, never at module top level, and add the Korean entry to `locales/ko.json`. `tests/i18n.test.ts` fails on missing, unused or mismatched entries, and the test suite runs with the Korean catalog loaded.

## Contributing

Issues and pull requests are welcome. Before opening a pull request, run `bun run typecheck && bun test`. For a change that follows a CLI update, include the census diff and the ledger rows it needs.

## Releasing

Bump `version` in `package.json`, commit, then tag and push:

```sh
git tag v0.2.1
git push origin v0.2.1
```

The [publish workflow](.github/workflows/publish.yml) checks the tag against `package.json`, runs the checks and publishes to npm with trusted publishing.

## License

[MIT](LICENSE)
