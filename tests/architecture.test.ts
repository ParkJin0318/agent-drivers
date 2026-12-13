import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { AGENT_KINDS } from "../protocol/agent-protocol.ts";

const root = resolve(import.meta.dir, "..");
const KIND_FOLDERS = AGENT_KINDS.map((kind) => join(root, kind) + "/");
const SUPPORT_FOLDERS = ["tests", "testing", "node_modules"];

function files(directory: string, skip: readonly string[]): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return skip.includes(entry.name) ? [] : files(path, skip);
    return /\.ts$/.test(entry.name) && !entry.name.endsWith(".d.ts") ? [path] : [];
  });
}

const everything = files(root, ["node_modules"]).filter((path) => path !== import.meta.path);
const code = files(root, SUPPORT_FOLDERS).filter((path) => !/\.test\./.test(path));
const shared = code.filter((path) => !KIND_FOLDERS.some((folder) => path.startsWith(folder)));
const name = (path: string) => relative(root, path);
const codeLines = (path: string) => readFileSync(path, "utf8").split("\n").map((line, index) => ({ line, at: `${name(path)}:${index + 1}` }))
  .filter(({ line }) => !/^\s*(\/\/|\*|\/\*)/.test(line));
const offending = (paths: readonly string[], pattern: RegExp) => paths.flatMap((path) => codeLines(path).filter(({ line }) => pattern.test(line)).map(({ at }) => at));

describe("패키지의 경계", () => {
  test("드라이버는 이 패키지 밖의 파일을 상대 경로로 가져오지 않는다", () => {
    const specifier = /(?:\bfrom|\bimport)\s+["']([^"'\n]+)["']|\bimport\(\s*["']([^"'\n]+)["']/g;
    const offenders = everything.flatMap((path) => [...readFileSync(path, "utf8").matchAll(specifier)]
      .map((match) => match[1] ?? match[2] ?? "")
      .filter((target) => target.startsWith(".") && relative(root, resolve(path, "..", target)).startsWith(".."))
      .map((target) => `${name(path)} → ${target}`));
    expect(offenders).toEqual([]);
  });

  test("드라이버가 가져오는 패키지는 런타임 모듈과 zod 뿐이다", () => {
    const specifier = /(?:\bfrom|\bimport)\s+["']([^"'.\n][^"'\n]*)["']/g;
    const allowed = (target: string) => /^(node:|bun:)/.test(target) || target === "bun" || target === "zod";
    const offenders = everything.flatMap((path) => [...readFileSync(path, "utf8").matchAll(specifier)]
      .map((match) => match[1]!).filter((target) => !allowed(target)).map((target) => `${name(path)} → ${target}`));
    expect(offenders).toEqual([]);
  });
});

describe("에이전트를 띄우는 길", () => {
  test("드라이버는 Agent SDK 를 가져오지 않고 claude -p 를 띄우지 않는다", () => {
    const sdk = /(?:\bfrom|\bimport|\brequire)\s*\(?\s*["']@anthropic-ai\/claude-agent-sdk["']/;
    const printMode = /["']-p["']|["']--print["']/;
    const printing = code.flatMap((path) => codeLines(path).filter(({ line }) => /claude/.test(line) && printMode.test(line)).map(({ at }) => at));
    expect([...offending(code, sdk), ...printing]).toEqual([]);
  });

  test("에이전트의 통신은 그 에이전트의 드라이버 폴더 밖으로 나오지 않는다", () => {
    const drivers = ["claude", "agy"];
    const offenders = files(root, ["tests", "node_modules"]).flatMap((path) => {
      const own = drivers.find((driver) => name(path).startsWith(`${driver}/`));
      const imports = [...readFileSync(path, "utf8").matchAll(/from "(\.{1,2}\/[^"]+)"/g)].map((match) => relative(root, join(path, "..", match[1]!)));
      return imports.filter((target) => {
        const driver = drivers.find((driverName) => target.startsWith(`${driverName}/`));
        if (driver === undefined || driver === own) return false;
        if (target === `${driver}/agent.ts` && own === undefined) return false;
        return !name(path).startsWith("testing/") && name(path) !== "index.ts";
      }).map((target) => `${name(path)} → ${target}`);
    });
    expect(offenders).toEqual([]);
  });

  test("에이전트 폴더 밖의 코드는 에이전트를 이름으로 가르지 않는다", () => {
    const literal = `["'\`](?:${AGENT_KINDS.join("|")})["'\`]`;
    const operand = "[\\w.?!]*(?:[aA]gent|[kK]ind)\\w*";
    const compared = new RegExp(`${operand}\\s*[!=]==?\\s*${literal}|${literal}\\s*[!=]==?\\s*${operand}|\\bcase\\s+${literal}\\s*:`);
    expect(offending(shared, compared)).toEqual([]);
  });

  test("에이전트의 연결은 세션의 코어만 짓는다 — 다른 코드는 정의의 connect 를 부르지 않는다", () => {
    const connects = /\.connect\(\s*[\w.]*[sS]pec\b|\.connect\([^)]*\bkind:\s*["'](?:new|resume|fork)["']/;
    const owner = join(root, "session", "agent-session.ts");
    expect(offending(code.filter((path) => path !== owner), connects)).toEqual([]);
    expect(connects.test(readFileSync(owner, "utf8"))).toBe(true);
  });

  test("에이전트 폴더 밖의 코드는 런의 결과 봉투를 짓지도 풀지도 않는다", () => {
    expect(offending(shared, /\b(?:is_error|structured_output)\b/)).toEqual([]);
    const result = /export interface AgentRunResult \{([\s\S]*?)\n\}/.exec(readFileSync(join(root, "run", "agent-runner.ts"), "utf8"))?.[1] ?? "";
    expect([...result.matchAll(/^ {2}readonly (\w+)\??:/gm)].map((match) => match[1])).toEqual(["text", "structured", "failure", "exitCode", "stderr"]);
  });

  test("에이전트 폴더 밖의 코드는 한 에이전트의 도구 이름과 입력의 칸 이름을 모른다", () => {
    const words = /\b(?:invoke_subagent|run_command|send_command_input|browser_subagent|subagent_type|CommandLine|AbsolutePath|TargetFile|SearchPath|toolSummary)\b/;
    expect(offending(shared, words)).toEqual([]);
  });
});
