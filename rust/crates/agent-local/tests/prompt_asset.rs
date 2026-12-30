use agent_protocol::{prompt_asset, render_prompt};

fn message<T>(result: jskit::Result<T>) -> String {
    result.err().expect("던져야 한다").message()
}

#[test]
fn 머리_없는_글은_매개변수가_없다() {
    let asset = prompt_asset("plain", "한 줄.\n두 줄.\n").unwrap();
    assert_eq!((asset.name.as_str(), asset.params.len(), asset.body.as_str()), ("plain", 0, "한 줄.\n두 줄."));
    assert_eq!(render_prompt(&asset, &[]).unwrap(), "한 줄.\n두 줄.");
}

#[test]
fn 본문의_자리표와_선언이_어긋나면_불러올_때_던진다() {
    assert!(message(prompt_asset("a", "---\nparams: a\n---\n{{a}} {{b}}")).contains("선언하지 않은 자리표 b"));
    assert!(message(prompt_asset("a", "---\nparams: a, b\n---\n{{a}}")).contains("본문에 없는 매개변수 b"));
    assert!(message(prompt_asset("a", "---\ncolor: red\n---\n글")).contains("모르는 머리 키"));
}

#[test]
fn 채울_값이_빠지거나_남으면_그릴_때_던진다() {
    let asset = prompt_asset("a", "---\nparams: name\n---\n안녕 {{name}}").unwrap();
    assert_eq!(render_prompt(&asset, &[("name", "진")]).unwrap(), "안녕 진");
    assert!(message(render_prompt(&asset, &[])).contains("채울 값이 없다 — name"));
    assert!(message(render_prompt(&asset, &[("name", "진"), ("extra", "x")])).contains("쓰지 않는 값 — extra"));
}

#[test]
fn 채운_값은_다시_해석하지_않는다_바깥_글의_자리표가_그대로_들어간다() {
    let asset = prompt_asset("a", "---\nparams: body, tail\n---\n{{body}} / {{tail}}").unwrap();
    assert_eq!(render_prompt(&asset, &[("body", "{{tail}}"), ("tail", "끝")]).unwrap(), "{{tail}} / 끝");
}

#[test]
fn 들여쓴_줄과_빈_줄은_지키고_끝의_빈_줄만_뗀다() {
    assert_eq!(prompt_asset("a", "---\n---\n# 제목\n\n  들여쓴 줄\n\n\n").unwrap().body, "# 제목\n\n  들여쓴 줄");
}
