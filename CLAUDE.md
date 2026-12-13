# agent-drivers

`@parkjin/agent-drivers` on npm: drivers that launch Claude Code, Antigravity (agy) and a local OpenAI-compatible model behind one connection contract, and wire their sessions, tools and permission gate. Consumer apps depend on an exact published version.

The package ships TypeScript source with no build step. Consumers run it on Bun (`package.json` `exports` point at `.ts` files), so every file listed in `files` is the published code.

## Layout

- `index.ts` — the public entry. Anything a consumer needs is re-exported here; other paths are private except the subpaths in `package.json` `exports`.
- `protocol/` — the agent protocol shared with UIs (`agent-protocol.ts`, `history.ts`, `session-panel.ts`, ...) and the translator seam (`protocol/i18n.ts`). Exported as `./protocol/*` so a consumer's shared code can import it without pulling in the drivers.
- `claude/`, `agy/`, `local/` — one folder per agent (`AGENT_KINDS` in `protocol/agent-protocol.ts`). Only these know an agent's wire format, tool names and fields.
- `connection/` — the `AgentConnection` contract and the child-process transport. `session/` — `AgentSession`, the single owner of a live connection. `run/` — one-shot headless runs. `gate/` — permission-gate hooks. `tools/` — MCP tool servers and their HTTP endpoint. `models/` — model catalog and usage probes. `agents/` — agent definitions, records, versions.
- `coverage/` — the ledger of every CLI wire feature and how each driver handles it (`claude.ts`, `agy.ts`), plus the wire census JSON. Rows marked `hosted(status, note)` are implemented by the consuming app and carry no path; the app keeps the places in its own rows and checks them with `hostedProblems` (`coverage/ledger.ts`).
- `testing/` — fakes exported as `./testing` for consumers' tests. `tests/` — this package's own tests (not published). `scripts/census.ts` — compares installed CLIs with the census.
- `locales/` — translations keyed by the English text (`ko.json`).

## Consumer boundary

Dependencies point one way: an app depends on this package, never the reverse, so any app can use it. Never write a consumer's name, CLI, env variable, file path, MCP server or skill name into code, prompts, ledger notes or tests (tests use neutral names such as `acme`). App-specific values come in through seams:

- `setAppName` (`agents/app-name.ts`) — Claude's client app env, agy and MCP `clientInfo`, the agy gate hook key and the agy plugin mark.
- `gateCommand` on `wireSession` (`session/wiring.ts`) and `HeadlessRunner` — the shell command an agent runs for the gate hook, per agent kind.
- `hosted(status, note)` ledger rows — the app lists where it implements them and checks with `hostedProblems`.

## Rules the tests enforce

`tests/architecture.test.ts` fails on these. Fix the design instead of working around the check.

- Nothing imports outside the package root by relative path; bare imports are only `node:*`, `bun:*`, `bun` and `zod` (the only peer dependency).
- Never import `@anthropic-ai/claude-agent-sdk` or launch `claude -p`; Claude runs as the interactive CLI over its stream-json wire.
- An agent's wire code stays in its folder; `claude/` and `agy/` never import each other. Code outside the kind folders never compares agent names or mentions agent tool or field names.
- Only `session/agent-session.ts` calls a definition's `connect`.
- Run-result envelopes keep the `AgentRunResult` shape (`run/agent-runner.ts`).
- `tests/coverage.test.ts` fails when a census item has no ledger row or a row points at a missing file or token, and `tests/i18n.test.ts` fails on a missing, unused or mismatched catalog entry.

## i18n

Messages go through `t("English text")` from `protocol/i18n.ts`, called at call time, never at module top level. The default translator returns English; a host injects its own with `setTranslator` and loads `locales/<locale>.json` into its catalog. Tests run in Korean (`bunfig.toml` preloads `tests/support/locale.ts`).

## Commands

- Check before committing: `bun run typecheck && bun test`.
- Census after a CLI update: `bun run census`, then `bun run census -- --write` and fill the new ledger rows.
- Release: bump `version` in `package.json`, commit, tag `v<version>` and push the tag. `.github/workflows/publish.yml` checks and publishes through npm trusted publishing.
- Developing together with a consumer app: `npm link` this folder into the app, then release and pin the new version there.

## Conventions

- Agent prompts, logs and test names are Korean.
- No code comments; names carry the meaning.
