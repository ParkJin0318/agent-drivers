mod support;

use std::path::Path;

use agent_core::{AgentSessionSpec, Env, ListedSession};
use agent_local::*;
use agent_protocol::{AgentKind, JsonObject};
use jskit::rt::{self, AbortSignal};
use serde_json::{Value, json};
use support::{golden, plant, strings};

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().unwrap().iter()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("글이 아니다: {value}"))
}

/// The length of the root the golden texts were cut with: a long text is cut by its characters, the root's among them.
const ROOT_LENGTH: usize = 68;

fn folder() -> (tempfile::TempDir, String) {
    let bare = std::env::temp_dir().join("local-golden-123456").as_os_str().len();
    let prefix = format!("local-golden-{}", "x".repeat(ROOT_LENGTH.saturating_sub(bare)));
    let folder = tempfile::Builder::new().prefix(&prefix).tempdir().unwrap();
    let root = folder.path().to_str().unwrap().to_owned();
    (folder, root)
}

fn masked(value: &Value, root: &str) -> Value {
    serde_json::from_str(&value.to_string().replace(root, "ROOT")).unwrap()
}

fn placed(value: &Value, root: &str) -> Value {
    serde_json::from_str(&value.to_string().replace("ROOT", root)).unwrap()
}

/// The golden texts hold what the grep of macOS says.
fn said_here(outcome: &Value) -> Value {
    let mut outcome = outcome.clone();
    if cfg!(not(target_os = "macos")) && outcome["text"] == "grep: parentheses not balanced" {
        outcome["text"] = json!("grep: Unmatched ( or \\(");
    }
    outcome
}

fn check(wrong: Vec<String>) {
    assert!(wrong.is_empty(), "{}개가 다르다\n{}", wrong.len(), wrong.join("\n"));
}

fn differs(name: impl std::fmt::Display, got: impl Into<Value>, wanted: &Value) -> Option<String> {
    let got = got.into();
    (got != *wanted).then(|| format!("[{name}]\n  받음 {got}\n  바람 {wanted}"))
}

fn shape_json(shape: &ToolShape) -> Value {
    let mut out = json!({ "kind": shape.kind, "title": shape.title });
    if let Some(locations) = &shape.locations {
        out["locations"] = json!(locations);
    }
    if let Some(diffs) = &shape.diffs {
        out["diffs"] = json!(diffs);
    }
    out
}

fn outcome_json(outcome: &ToolOutcome) -> Value {
    json!({ "text": outcome.text, "failed": outcome.failed })
}

fn env_of(value: &Value) -> Env {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn 시스템_프롬프트와_환경_글() {
    let mut wrong = Vec::new();
    for case in rows(&golden("prompt")) {
        let (kept, root) = folder();
        plant(kept.path(), &case["files"]);
        let spec = AgentSessionSpec {
            system_prompt_append: case.get("append").and_then(Value::as_str).map(str::to_owned),
            additional_directories: strings(&case["additional"]),
            bare: case["bare"] == true,
            isolated: case["isolated"] == true,
            ..AgentSessionSpec::new(AgentKind::Local, root.clone(), "")
        };
        let platform = if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS };
        let environment = local_environment(&spec, case["now"].as_i64().unwrap()).replace(&root, "ROOT").replace(platform, "PLATFORM");
        wrong.extend(differs("system", local_system_prompt(&spec), &case["system"]));
        wrong.extend(differs("environment", environment, &case["environment"]));
    }
    check(wrong);
}

#[test]
fn 내장_도구의_모양과_결과_글() {
    rt::run(async {
        let (cases, (kept, root)) = (golden("tools"), folder());
        plant(kept.path(), &cases["files"]);
        let mut wrong = Vec::new();
        for step in rows(&cases["steps"]) {
            let real = placed(step, &root);
            let tool = builtin_tool(text(&step["tool"])).unwrap();
            let shape = shape_json(&(tool.shape)(&real["input"], &root));
            let env = env_of(real.get("env").unwrap_or(&cases["base"]));
            let context = ToolContext { cwd: root.clone(), env, signal: AbortSignal::never() };
            let outcome = match (tool.run)(real["input"].clone(), context).await {
                Ok(outcome) => outcome_json(&outcome),
                Err(error) => json!({ "broke": error.to_string() }),
            };
            let name = format!("{} {}", text(&step["tool"]), step["input"]);
            wrong.extend(differs(format!("{name} shape"), masked(&shape, &root), &step["shape"]));
            wrong.extend(differs(name, masked(&outcome, &root), &said_here(&step["outcome"])));
        }
        check(wrong);
    });
}

fn mcp_tool(value: &Value) -> McpTool {
    McpTool {
        server: text(&value["server"]).to_owned(),
        name: text(&value["name"]).to_owned(),
        full_name: text(&value["fullName"]).to_owned(),
        description: text(&value["description"]).to_owned(),
        input_schema: value["inputSchema"].as_object().unwrap().clone(),
        always_load: value["alwaysLoad"] == true,
    }
}

#[test]
fn 도구_찾기의_순위와_글() {
    let cases = golden("search");
    let tools: Vec<McpTool> = rows(&cases["tools"]).map(mcp_tool).collect();
    let first = |count: &Value| &tools[..count.as_u64().unwrap() as usize];
    let mut wrong = Vec::new();
    wrong.extend(differs("chatTool", json!(chat_tool(&tools[0])), &cases["chat"]));
    wrong.extend(differs("toolSearchTool", json!(tool_search_tool(&tools[..5])), &cases["searchTool"]));
    wrong.extend(differs("callToolTool", json!(call_tool_tool()), &cases["callTool"]));
    for case in rows(&cases["searches"]) {
        let found: Vec<String> = search_tools(&tools, case["input"].as_object().unwrap()).into_iter().map(|tool| tool.full_name).collect();
        wrong.extend(differs(&case["input"], json!(found), &case["found"]));
    }
    for case in rows(&cases["texts"]) {
        wrong.extend(differs(&case["count"], search_result_text(first(&case["count"])), &case["text"]));
    }
    for case in rows(&cases["defers"]) {
        wrong.extend(differs(case, should_defer(first(&case["count"]), case["size"].as_i64().unwrap()), &case["defer"]));
    }
    let pinned: Vec<McpTool> = tools.iter().filter(|tool| tool.always_load).cloned().collect();
    wrong.extend(differs("pinnedOnly", should_defer(&pinned, 1), &cases["pinnedOnly"]));
    check(wrong);
}

#[test]
fn 스킬_팩의_목록과_본문() {
    rt::run(async {
        let (cases, (kept, root)) = (golden("skills"), folder());
        plant(kept.path(), &cases["files"]);
        let skills = pack_skills(&strings(&placed(&cases["packs"], &root)));
        let listed: Vec<Value> =
            skills.iter().map(|skill| json!({ "id": skill.id, "name": skill.name, "summary": skill.summary, "file": skill.file })).collect();
        let mut wrong = Vec::new();
        wrong.extend(differs("skills", masked(&json!(listed), &root), &cases["skills"]));
        let tool = skill_tool(&skills).unwrap();
        wrong.extend(differs("description", tool.description.clone(), &cases["description"]));
        wrong.extend(differs("parameters", tool.parameters.clone(), &cases["parameters"]));
        for case in rows(&cases["calls"]) {
            let context = ToolContext { cwd: root.clone(), env: Env::new(), signal: AbortSignal::never() };
            wrong.extend(differs(&case["input"], masked(&shape_json(&(tool.shape)(&case["input"], &root)), &root), &case["shape"]));
            let outcome = (tool.run)(case["input"].clone(), context).await.unwrap();
            wrong.extend(differs(&case["input"], masked(&outcome_json(&outcome), &root), &case["outcome"]));
        }
        check(wrong);
        assert!(skill_tool(&[]).is_none());
    });
}

#[test]
fn 토큰_주소_모델_이름_머리글_자르기() {
    let cases = golden("helpers");
    let mut wrong = Vec::new();
    for case in rows(&cases["tokens"]) {
        wrong.extend(differs(&case["text"], estimate_tokens(text(&case["text"])), &case["tokens"]));
    }
    for case in rows(&cases["urls"]) {
        wrong.extend(differs(case, normalize_base_url(case.get("url").and_then(Value::as_str)), &case["base"]));
    }
    for case in rows(&cases["models"]) {
        wrong.extend(differs(&case["id"], model_display_name(text(&case["id"])), &case["name"]));
    }
    for case in rows(&cases["fronts"]) {
        let (fields, body) = frontmatter(text(&case["text"]));
        let fields: Vec<Value> = fields.iter().map(|(key, value)| json!([key, value])).collect();
        wrong.extend(differs(&case["text"], json!(fields), &case["fields"]));
        wrong.extend(differs(&case["text"], body, &case["body"]));
    }
    for case in rows(&cases["clips"]) {
        wrong.extend(differs(case, clip(text(&case["text"]), case["limit"].as_u64().unwrap() as usize), &case["clipped"]));
    }
    check(wrong);
}

fn bare(session: Option<ListedSession>) -> Value {
    let mut entry: JsonObject = match session {
        Some(session) => serde_json::to_value(session).unwrap().as_object().unwrap().clone(),
        None => return Value::Null,
    };
    entry.shift_remove("updatedAt");
    Value::Object(entry)
}

#[test]
fn 저장된_대화의_목록과_되살리기() {
    let (cases, (kept, root)) = (golden("store"), folder());
    plant(kept.path(), &cases["files"]);
    let files = LocalSessionFiles::new(root);
    let store = local_session_store(files.clone());
    let mut wrong = Vec::new();
    for case in rows(&cases["sessions"]) {
        let id = text(&case["id"]);
        wrong.extend(differs(format!("{id} exists"), files.exists(id), &case["exists"]));
        wrong.extend(differs(format!("{id} info"), bare(store.info(id, "/w").unwrap()), &case["info"]));
        wrong.extend(differs(format!("{id} read"), json!(store.read(id, "/w").unwrap()), &case["read"]));
    }
    let listed = |cwd: Option<&str>| {
        let mut ids: Vec<String> = files.list(cwd, None).into_iter().map(|entry| entry.session_id).collect();
        ids.sort();
        json!(ids)
    };
    wrong.extend(differs("all", listed(None), &cases["all"]));
    wrong.extend(differs("other", listed(Some("/other")), &cases["other"]));
    wrong.extend(differs("none", listed(Some("/none")), &cases["none"]));
    check(wrong);
    assert!(Path::new(&files.directory).is_dir());
}
