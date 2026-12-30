use indexmap::IndexMap;
use jskit::regex::RegexExt;
use jskit::{Result, bail, text};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptAsset {
    pub name: String,
    pub params: Vec<String>,
    pub body: String,
}

fn placeholders(body: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for captures in jskit::re!(r"\{\{([A-Za-z][A-Za-z0-9]*)\}\}").captures_iter(body).map_while(Result::ok) {
        let name = &captures[1];
        if !found.iter().any(|own| own == name) {
            found.push(name.to_owned());
        }
    }
    found
}

/// Read a prompt file: `include_str!` it and give it its name.
pub fn prompt_asset(name: &str, source: &str) -> Result<PromptAsset> {
    let head = jskit::re!(r"^---\n((?:[\s\S]*?\n)?)---(?:\n|$)").captures(source).ok().flatten();
    let mut fields = IndexMap::new();
    for line in head.as_ref().and_then(|head| head.get(1)).map_or("", |lines| lines.as_str()).split('\n') {
        if text::trim(line).is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else { bail!("프롬프트 {name}: 머리 줄을 읽지 못했다 — {line}") };
        fields.insert(text::trim(key), text::trim(value));
    }
    if let Some(key) = fields.keys().find(|key| **key != "params") {
        bail!("프롬프트 {name}: 모르는 머리 키 {key}");
    }
    let params: Vec<String> = fields.get("params").unwrap_or(&"").split(',').map(text::trim).filter(|param| !param.is_empty()).map(str::to_owned).collect();
    let body = text::trim_end(head.and_then(|head| head.get(0)).map_or(source, |head| &source[head.end()..])).to_owned();
    let used = placeholders(&body);
    let undeclared: Vec<_> = used.iter().filter(|param| !params.contains(param)).cloned().collect();
    let unused: Vec<_> = params.iter().filter(|param| !used.contains(param)).cloned().collect();
    if !undeclared.is_empty() {
        bail!("프롬프트 {name}: 선언하지 않은 자리표 {}", undeclared.join(", "));
    }
    if !unused.is_empty() {
        bail!("프롬프트 {name}: 본문에 없는 매개변수 {}", unused.join(", "));
    }
    Ok(PromptAsset { name: name.to_owned(), params, body })
}

pub fn render_prompt(asset: &PromptAsset, values: &[(&str, &str)]) -> Result<String> {
    let missing: Vec<_> = asset.params.iter().filter(|param| !values.iter().any(|(key, _)| key == param)).cloned().collect();
    let extra: Vec<_> = values.iter().map(|(key, _)| *key).filter(|key| !asset.params.iter().any(|param| param == key)).collect();
    if !missing.is_empty() {
        bail!("프롬프트 {}: 채울 값이 없다 — {}", asset.name, missing.join(", "));
    }
    if !extra.is_empty() {
        bail!("프롬프트 {}: 쓰지 않는 값 — {}", asset.name, extra.join(", "));
    }
    Ok(jskit::re!(r"\{\{([A-Za-z][A-Za-z0-9]*)\}\}")
        .replace_with(&asset.body, |captures| values.iter().find(|(key, _)| *key == &captures[1]).map(|(_, value)| (*value).to_owned()).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(source: &str) -> String {
        prompt_asset("인사", source).unwrap_err().to_string()
    }

    #[test]
    fn 머리는_줄을_다_읽은_뒤에_키를_본다() {
        assert_eq!(failure("---\ntitle: x\nparams\n---\n본문"), "프롬프트 인사: 머리 줄을 읽지 못했다 — params");
        assert_eq!(failure("---\ntitle: x\nkind: y\n---\n본문"), "프롬프트 인사: 모르는 머리 키 title");
        assert_eq!(prompt_asset("인사", "---\nparams: a\nparams: b, c\n---\n{{b}} {{c}}\n").unwrap().params, ["b", "c"]);
    }
}
