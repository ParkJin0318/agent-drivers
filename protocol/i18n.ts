export type Message = string | { readonly message: string; readonly context: string };
export type Params = Readonly<Record<string, unknown>>;
export type Catalog = Readonly<Record<string, string>>;

export interface Translator {
  t(message: Message, params?: Params): string;
  intlLocale(): string;
}

const pluralRules = new Map<string, Intl.PluralRules>();
const dateFormatters = new Map<string, Intl.DateTimeFormat>();

export function messageKey(message: Message): string {
  return typeof message === "string" ? message : `${message.context}|${message.message}`;
}

export function catalogTranslator(intlTag: string, catalog: Catalog = {}): Translator {
  return {
    t(message, params) {
      const source = typeof message === "string" ? message : message.message;
      const text = catalog[messageKey(message)] ?? source;
      return params === undefined ? text : format(text, params, intlTag);
    },
    intlLocale: () => intlTag,
  };
}

let translator: Translator = catalogTranslator("en-US");

export function setTranslator(next: Translator): void {
  translator = next;
}

export function t(message: Message, params?: Params): string {
  return translator.t(message, params);
}

export function intlLocale(): string {
  return translator.intlLocale();
}

export function dateFormatter(options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  const key = `${intlLocale()}|${JSON.stringify(options)}`;
  let formatter = dateFormatters.get(key);
  if (formatter === undefined) {
    formatter = new Intl.DateTimeFormat(intlLocale(), options);
    dateFormatters.set(key, formatter);
  }
  return formatter;
}

const PLACEHOLDER = /^\{([A-Za-z_$][\w$]*)(\}|\s*,\s*(plural|selectordinal)\s*,)/;
const PLURAL_OPTION = /^\s*(=\d+|zero|one|two|few|many|other)\s*\{/;

function closingBrace(text: string, open: number): number {
  let depth = 0;
  for (let i = open; i < text.length; i += 1) {
    if (text[i] === "{") depth += 1;
    else if (text[i] === "}") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function selectPlural(body: string, count: number, type: Intl.PluralRuleType, intlTag: string): string | undefined {
  const options = new Map<string, string>();
  let rest = body;
  for (let match = PLURAL_OPTION.exec(rest); match !== null; match = PLURAL_OPTION.exec(rest)) {
    const open = match[0].length - 1;
    const close = closingBrace(rest, open);
    if (close < 0) return undefined;
    options.set(match[1]!, rest.slice(open + 1, close));
    rest = rest.slice(close + 1);
  }
  const key = `${intlTag}|${type}`;
  let rules = pluralRules.get(key);
  if (rules === undefined) {
    rules = new Intl.PluralRules(intlTag, { type });
    pluralRules.set(key, rules);
  }
  return options.get(`=${count}`) ?? options.get(rules.select(count)) ?? options.get("other");
}

export function format(text: string, params: Params, intlTag = "en-US"): string {
  let out = "";
  let at = 0;
  for (let open = text.indexOf("{"); open >= 0; open = text.indexOf("{", at)) {
    out += text.slice(at, open);
    const match = PLACEHOLDER.exec(text.slice(open));
    const name = match?.[1];
    if (match === null || name === undefined || !Object.hasOwn(params, name)) {
      out += "{";
      at = open + 1;
      continue;
    }
    if (match[2] === "}") {
      out += String(params[name]);
      at = open + match[0].length;
      continue;
    }
    const close = closingBrace(text, open);
    const count = Number(params[name]);
    const type = match[3] === "selectordinal" ? "ordinal" : "cardinal";
    const chosen = close < 0 ? undefined : selectPlural(text.slice(open + match[0].length, close), count, type, intlTag);
    if (close < 0 || chosen === undefined) {
      out += "{";
      at = open + 1;
      continue;
    }
    out += format(chosen.replaceAll("#", String(count)), params, intlTag);
    at = close + 1;
  }
  return out + text.slice(at);
}
