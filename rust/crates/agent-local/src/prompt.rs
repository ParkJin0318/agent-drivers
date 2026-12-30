use std::fs;
use std::sync::LazyLock;

use agent_core::AgentSessionSpec;
use agent_protocol::{PromptAsset, prompt_asset, render_prompt};
use jskit::{text, time};

use crate::paths::join;

const INSTRUCTION_LIMIT: usize = 6_000;
pub const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

static SYSTEM: LazyLock<PromptAsset> = LazyLock::new(|| prompt_asset("local-system", include_str!("../prompts/local-system.md")).expect("local-system"));
static ENVIRONMENT: LazyLock<PromptAsset> =
    LazyLock::new(|| prompt_asset("local-environment", include_str!("../prompts/local-environment.md")).expect("local-environment"));

fn instructions(cwd: &str) -> Option<String> {
    INSTRUCTION_FILES.iter().find_map(|name| {
        let bytes = fs::read(join(cwd, name)).ok()?;
        let source = String::from_utf8_lossy(&bytes);
        let body = text::trim(&source);
        if body.is_empty() {
            return None;
        }
        let rest = if text::len(body) > INSTRUCTION_LIMIT { "\n… (이하 생략)" } else { "" };
        Some(format!("## 프로젝트 지시({name})\n\n{}{rest}", text::slice(body, 0, INSTRUCTION_LIMIT as i64)))
    })
}

fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        name => name,
    }
}

pub fn local_system_prompt(spec: &AgentSessionSpec) -> String {
    let append = spec.system_prompt_append.as_deref().map(text::trim).filter(|append| !append.is_empty());
    let extra = append.map_or_else(String::new, |append| format!("\n{append}"));
    render_prompt(&SYSTEM, &[("extra", &extra)]).expect("local-system")
}

pub fn local_environment(spec: &AgentSessionSpec, now: i64) -> String {
    let mut extra = String::new();
    if !spec.additional_directories.is_empty() {
        extra.push_str(&format!("\n- 함께 쓸 수 있는 폴더: {}", spec.additional_directories.join(", ")));
    }
    if !spec.bare
        && !spec.isolated
        && let Some(project) = instructions(&spec.cwd)
    {
        extra.push_str("\n\n");
        extra.push_str(&project);
    }
    let today = time::here(now);
    let date = format!("{:04}-{:02}-{:02}", today.year(), today.month(), today.day());
    let values = [("cwd", spec.cwd.as_str()), ("date", &date), ("platform", platform()), ("extra", &extra)];
    text::trim(&render_prompt(&ENVIRONMENT, &values).expect("local-environment")).to_owned()
}
