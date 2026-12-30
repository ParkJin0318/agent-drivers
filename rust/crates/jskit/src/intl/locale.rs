const ALIASES: &str = include_str!("locale_aliases.txt");
const NAMES: &str = include_str!("language_names.txt");
const WHOLE_TAGS: &[(&str, &str)] =
    &[("art-lojban", "jbo"), ("hy-arevela", "hy"), ("hy-arevmda", "hyw"), ("zh-guoyu", "cmn"), ("zh-hakka", "hak"), ("zh-xiang", "hsn")];

fn look_up(table: &'static str, key: &str) -> Option<&'static str> {
    table.lines().filter_map(|line| line.split_once('\t')).find(|(from, _)| *from == key).map(|(_, to)| to)
}

/// `new Intl.DisplayNames([tag], { type: "language" }).of(code)`; `None` where the constructor or `of` throws.
/// Only a language's name in itself is known, which is what the callers ask for; any other code comes back as it is.
pub fn language_name(tag: &str, code: &str) -> Option<String> {
    let tag = canonical_locale(tag)?;
    if code.split('-').any(|part| part.len() == 1) {
        return None;
    }
    let code = canonical_locale(code)?;
    let name = if tag == code { look_up(NAMES, &code) } else { None };
    Some(name.map_or(code, str::to_owned))
}

/// `Intl.getCanonicalLocales(tag)[0]`; `None` where it throws.
pub fn canonical_locale(tag: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    if let Some((_, whole)) = WHOLE_TAGS.iter().find(|(from, _)| *from == lower) {
        return Some((*whole).to_owned());
    }
    let mut rest = lower.split('-').peekable();
    let alphabetic = |part: &str| part.bytes().all(|b| b.is_ascii_alphabetic());
    let alphanumeric = |part: &str| part.bytes().all(|b| b.is_ascii_alphanumeric());

    let language = rest.next().filter(|part| matches!(part.len(), 2 | 3 | 5..=8) && alphabetic(part))?;
    let mut out = look_up(ALIASES, language).unwrap_or(language).to_owned();
    if let Some(script) = rest.next_if(|part| part.len() == 4 && alphabetic(part)) {
        out.push('-');
        out.push_str(&script[..1].to_ascii_uppercase());
        out.push_str(&script[1..]);
    }
    if let Some(region) = rest.next_if(|part| part.len() == 2 && alphabetic(part) || part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())) {
        let region = format!("-{}", region.to_ascii_uppercase());
        out.push_str(look_up(ALIASES, &region).unwrap_or(&region));
    }
    let mut variants = Vec::new();
    while let Some(variant) = rest.next_if(|part| alphanumeric(part) && (matches!(part.len(), 5..=8) || part.len() == 4 && part.as_bytes()[0].is_ascii_digit()))
    {
        if variants.contains(&variant) {
            return None;
        }
        variants.push(variant);
    }
    variants.sort_unstable();
    let posix = variants.contains(&"posix");
    for variant in variants.iter().filter(|variant| **variant != "posix") {
        out.push('-');
        out.push_str(variant);
    }
    if posix {
        out.push_str("-u-va-posix");
    }
    let mut open = false;
    let mut private = false;
    for part in rest {
        let singleton = part.len() == 1 && !private;
        if !alphanumeric(part) || part.is_empty() || part.len() > 8 || singleton && open || !singleton && !private && out_of_extension(&out, open) {
            return None;
        }
        private |= part == "x";
        if part == "true" && !private && !open {
            continue;
        }
        open = singleton;
        out.push('-');
        out.push_str(part);
    }
    (!open).then_some(out)
}

fn out_of_extension(out: &str, open: bool) -> bool {
    !open && !out.split('-').skip(1).any(|part| part.len() == 1)
}
