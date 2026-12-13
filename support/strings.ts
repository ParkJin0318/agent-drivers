const segmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" });

export function prefixCharacters(text: string, count: number): string {
  if (text.length <= count) return text;
  let taken = 0;
  for (const segment of segmenter.segment(text)) {
    if (taken === count) return text.slice(0, segment.index);
    taken += 1;
  }
  return text;
}

const WHITESPACES_AND_NEWLINES = /^[\p{Zs}\p{Zl}\p{Zp}\t\n\v\f\r\x85]+|[\p{Zs}\p{Zl}\p{Zp}\t\n\v\f\r\x85]+$/gu;

export function trimWhitespacesAndNewlines(text: string): string {
  return text.replace(WHITESPACES_AND_NEWLINES, "");
}

export function splitOmittingEmpty(text: string, separator: string): string[] {
  return text.split(separator).filter((part) => part !== "");
}

export function formatFixed(value: number, digits: number): string {
  if (!Number.isFinite(value)) return String(value);
  const scaled = Math.abs(value) * 2 ** (digits + 1);
  if (Number.isInteger(scaled) && scaled % 2 === 1) {
    const factor = 10 ** digits;
    const lower = Math.floor(Math.abs(value) * factor);
    const chosen = lower % 2 === 0 ? lower : lower + 1;
    const text = (chosen / factor).toFixed(digits);
    return value < 0 && chosen !== 0 ? `-${text}` : text;
  }
  return value.toFixed(digits);
}

export function lastPathComponent(path: string): string {
  if (path === "") return "";
  let end = path.length;
  while (end > 0 && path[end - 1] === "/") end -= 1;
  if (end === 0) return "/";
  const start = path.lastIndexOf("/", end - 1);
  return path.slice(start + 1, end);
}
