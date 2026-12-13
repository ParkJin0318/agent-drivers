import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { bracesBalanced, hasHangul, messageCalls, placeholderNames, sourceFiles, type MessageCall } from "./support/i18n-scan.ts";

const ROOT = join(import.meta.dir, "..");
const DIRS = readdirSync(ROOT, { withFileTypes: true })
  .filter((entry) => entry.isDirectory() && !["node_modules", "tests", "locales"].includes(entry.name))
  .map((entry) => entry.name);

const calls: MessageCall[] = [...sourceFiles(ROOT, DIRS), join(ROOT, "index.ts")].flatMap((path) => messageCalls(ROOT, path));
const LOCALES = readdirSync(join(ROOT, "locales")).filter((name) => name.endsWith(".json")).map((name) => name.replace(/\.json$/, ""));
const catalogs = new Map(LOCALES.map((locale) => [
  locale, JSON.parse(readFileSync(join(ROOT, "locales", `${locale}.json`), "utf8")) as Record<string, string>,
]));

const where = (call: MessageCall) => `${call.file}: ${call.snippet}`;

describe("드라이버의 글 — t 는 영어 원문을 열쇠로 카탈로그에서 글을 찾는다", () => {
  test("검사가 소스의 t 호출을 찾는다", () => {
    expect(calls.length).toBeGreaterThan(200);
  });

  test("t 의 첫 인자는 글자 그대로의 영어 문장이거나 { message, context } 다", () => {
    const bad = calls.filter((call) => call.key === undefined || call.message === "" || hasHangul(call.key)).map(where);
    expect(bad).toEqual([]);
  });

  test("t 에 넘기는 값에 한국어 글이 없다(언어마다 다른 글은 카탈로그에 둔다)", () => {
    expect(calls.filter((call) => hasHangul(call.source)).map(where)).toEqual([]);
  });

  test("모듈 최상위에서 t 를 부르지 않는다 — 언어는 부르는 때에 정해진다", () => {
    expect(calls.filter((call) => call.topLevel).map(where)).toEqual([]);
  });

  test("영어 원문의 자리표시자는 호출이 모두 넘긴다", () => {
    const bad = calls
      .filter((call) => call.message !== undefined && call.params !== undefined)
      .filter((call) => [...placeholderNames(call.message!)].some((name) => !call.params!.has(name)))
      .map(where);
    expect(bad).toEqual([]);
  });
});

describe.each(LOCALES)("카탈로그 %s", (locale) => {
  const catalog = catalogs.get(locale)!;

  test("소스의 모든 문장이 카탈로그에 있다", () => {
    expect(calls.filter((call) => call.key !== undefined && catalog[call.key] === undefined).map(where)).toEqual([]);
  });

  test("번역 글의 자리표시자는 호출이 넘기는 값 안에 있다", () => {
    const bad = calls.flatMap((call) => {
      if (call.key === undefined || call.params === undefined) return [];
      const text = catalog[call.key];
      if (text === undefined) return [];
      const unknown = [...placeholderNames(text)].filter((name) => !call.params!.has(name));
      return unknown.length === 0 ? [] : [`${where(call)} -> {${unknown.join("}, {")}}`];
    });
    expect(bad).toEqual([]);
  });

  test("쓰지 않는 문장이 카탈로그에 남지 않는다", () => {
    const used = new Set(calls.flatMap((call) => (call.key === undefined ? [] : [call.key])));
    expect(Object.keys(catalog).filter((key) => !used.has(key))).toEqual([]);
  });

  test("번역 글은 비어 있지 않고 중괄호와 복수형의 짝이 맞는다", () => {
    const bad = Object.entries(catalog).filter(([, value]) => {
      if (value.trim() === "" || !bracesBalanced(value)) return true;
      const forms = [...value.matchAll(/\{[\w$]+\s*,\s*(?:plural|selectordinal)\s*,/g)].length;
      return forms > 0 && [...value.matchAll(/(?:^|[\s}])other\s*\{/g)].length < forms;
    }).map(([key]) => key);
    expect(bad).toEqual([]);
  });
});
