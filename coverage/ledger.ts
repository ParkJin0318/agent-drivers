import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export type CoverageStatus = "wired" | "emulated" | "excluded" | "pending";

export interface CoverageRow {
  status: CoverageStatus;
  where?: string;
  note?: string;
  token?: string | false;
  observed?: boolean;
  hosted?: boolean;
}

export interface CoverageRule {
  pattern: RegExp;
  row: CoverageRow;
}

export interface CoverageGroup {
  rows: Record<string, CoverageRow>;
  rules?: CoverageRule[];
}

export const wired = (where: string, note?: string, token?: string | false): CoverageRow =>
  ({ status: "wired", where, ...(note !== undefined ? { note } : {}), ...(token !== undefined ? { token } : {}) });
export const emulated = (where: string, note: string): CoverageRow => ({ status: "emulated", where, note });
export const excluded = (note: string): CoverageRow => ({ status: "excluded", note });
export const pending = (note: string): CoverageRow => ({ status: "pending", note });
export const observed = (row: CoverageRow): CoverageRow => ({ ...row, observed: true });
export const hosted = (status: "wired" | "emulated", note: string): CoverageRow => ({ status, note, hosted: true });

export function each(names: readonly string[], row: CoverageRow): Record<string, CoverageRow> {
  return Object.fromEntries(names.map((name) => [name, row]));
}

export function coverageOf(group: CoverageGroup, item: string): { row?: CoverageRow; ambiguous: boolean } {
  const exact = group.rows[item];
  const matched = (group.rules ?? []).filter((rule) => new RegExp(`^(?:${rule.pattern.source})$`).test(item));
  if (exact !== undefined) return { row: exact, ambiguous: matched.length > 0 };
  return { ...(matched[0] !== undefined ? { row: matched[0].row } : {}), ambiguous: matched.length > 1 };
}

export interface CoverageProblem {
  group: string;
  item: string;
  problem: string;
}

const DRIVERS_ROOT = join(import.meta.dir, "..");

type Reader = (where: string) => string | undefined;

function fileReader(root: string): Reader {
  const files = new Map<string, string | undefined>();
  return (where) => {
    if (!files.has(where)) {
      const path = join(root, where);
      files.set(where, existsSync(path) ? readFileSync(path, "utf8") : undefined);
    }
    return files.get(where);
  };
}

function noteProblems(name: string, item: string, row: CoverageRow): CoverageProblem[] {
  const needsNote = row.status === "excluded" || row.status === "emulated" || row.hosted === true;
  return needsNote && (row.note === undefined || row.note.trim() === "") ? [{ group: name, item, problem: "까닭이 없습니다" }] : [];
}

function placeProblems(name: string, item: string, row: CoverageRow, read: Reader, tokenOf: (item: string) => string): CoverageProblem[] {
  if (row.status !== "wired" && row.status !== "emulated") return [];
  if (row.where === undefined) return [{ group: name, item, problem: "자리가 없습니다" }];
  const text = read(row.where);
  if (text === undefined) return [{ group: name, item, problem: `자리의 파일이 없습니다: ${row.where}` }];
  if (row.status === "wired" && row.token !== false) {
    const token = row.token ?? tokenOf(item);
    if (!text.includes(token)) return [{ group: name, item, problem: `${row.where} 에 「${token}」 이 없습니다` }];
  }
  return [];
}

function hostedPlaceProblems(name: string, item: string, row: CoverageRow): CoverageProblem[] {
  return row.where === undefined ? [] : [{ group: name, item, problem: "앱 몫 줄의 자리는 앱의 기준표에 적습니다" }];
}

export function checkCoverage(name: string, items: readonly string[], group: CoverageGroup, tokenOf: (item: string) => string = (item) => item): CoverageProblem[] {
  const problems: CoverageProblem[] = [];
  const known = new Set(items);
  const read = fileReader(DRIVERS_ROOT);
  const verify = (item: string, row: CoverageRow): void => {
    problems.push(...noteProblems(name, item, row), ...(row.hosted === true ? hostedPlaceProblems(name, item, row) : placeProblems(name, item, row, read, tokenOf)));
  };
  for (const item of items) {
    const { row, ambiguous } = coverageOf(group, item);
    if (row === undefined) problems.push({ group: name, item, problem: "기준표에 줄이 없습니다" });
    else if (ambiguous) problems.push({ group: name, item, problem: "줄이나 규칙 둘 이상에 걸립니다" });
    else verify(item, row);
  }
  for (const [item, row] of Object.entries(group.rows)) {
    if (known.has(item)) continue;
    if (row.observed !== true) problems.push({ group: name, item, problem: "조사표에 없는 항목입니다(없어졌으면 줄을 지우고, 실측으로 안 것이면 observed 로 적습니다)" });
    else verify(item, row);
  }
  return problems;
}

export function hostedProblems(
  name: string, group: CoverageGroup, host: Readonly<Record<string, CoverageRow>>, hostRoot: string, tokenOf: (item: string) => string = (item) => item,
): CoverageProblem[] {
  const read = fileReader(hostRoot);
  const rows: [string, CoverageRow][] = [...Object.entries(group.rows), ...(group.rules ?? []).map((rule): [string, CoverageRow] => [rule.pattern.source, rule.row])];
  const hostedRows = new Map(rows.filter(([, row]) => row.hosted === true));
  const problems: CoverageProblem[] = [];
  for (const [item, row] of hostedRows) {
    const own = host[item];
    if (own === undefined) {
      problems.push({ group: name, item, problem: "앱의 기준표에 줄이 없습니다" });
      continue;
    }
    if (own.status !== row.status) problems.push({ group: name, item, problem: `드라이버 줄은 ${row.status} 인데 앱의 줄은 ${own.status} 입니다` });
    problems.push(...noteProblems(name, item, own), ...placeProblems(name, item, own, read, tokenOf));
  }
  for (const item of Object.keys(host)) {
    if (!hostedRows.has(item)) problems.push({ group: name, item, problem: "드라이버 기준표가 앱 몫으로 적지 않은 항목입니다" });
  }
  return problems;
}

export function coverageCounts(items: readonly string[], group: CoverageGroup): Record<CoverageStatus, number> {
  const counts: Record<CoverageStatus, number> = { wired: 0, emulated: 0, excluded: 0, pending: 0 };
  const all = new Set([...items, ...Object.keys(group.rows)]);
  for (const item of all) {
    const row = coverageOf(group, item).row;
    if (row !== undefined) counts[row.status] += 1;
  }
  return counts;
}
