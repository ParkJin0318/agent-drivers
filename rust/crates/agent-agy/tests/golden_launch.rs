mod support;

use std::fs::{self, File};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use agent_agy::{AgyAgentOptions, AgyGate, AgyHooks, AgyTerminal, agy_agent, agy_token_event, parse_agy_mcp_list};
use agent_core::{AgentGateDialect, AgentHookDialect, AgentHookNote, AgentSessionSpec, AgentTerminal, GateCommand, GateDecision};
use agent_protocol::AgentKind;
use jskit::{json as js, re};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use support::korean;

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_else(|| panic!("{key} 가 글이 아니다: {value}"))
}

fn plain(value: impl Serialize) -> Value {
    js::parse(&js::stringify(&serde_json::to_value(value).unwrap())).unwrap()
}

fn given_spec(agent: AgentKind, given: &Value) -> AgentSessionSpec {
    fn read<T: DeserializeOwned>(given: &Value, key: &str) -> Option<T> {
        given.get(key).map(|value| serde_json::from_value(value.clone()).unwrap())
    }
    let mut spec = AgentSessionSpec::new(agent, string(given, "cwd"), string(given, "executable"));
    spec.env = read(given, "env").unwrap();
    spec.packs = read(given, "packs").unwrap();
    spec.additional_directories = read(given, "additionalDirectories").unwrap();
    spec.mcp_servers = read(given, "mcpServers").unwrap();
    spec.system_prompt_append = read(given, "systemPromptAppend");
    spec.isolated = given["isolated"] == true;
    spec.no_builtin_tools = given["noBuiltinTools"] == true;
    spec.thinking_off = given["thinkingOff"] == true;
    spec.thinking_display = read(given, "thinkingDisplay");
    spec.bare = given["bare"] == true;
    spec.persona = read(given, "persona");
    spec.skip_permissions = given["skipPermissions"] == true;
    spec.subagents = read(given, "subagents");
    spec.allowed_tools = read(given, "allowedTools");
    spec.denied_tools = read(given, "deniedTools");
    spec.gate_command = read::<String>(given, "gateCommand").map(|command| -> GateCommand { Rc::new(move |kind| format!("{command} {kind}")) });
    spec
}

fn plant(root: &Path, files: &Value) {
    for file in files.as_array().unwrap() {
        let path = root.join(file[0].as_str().unwrap());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, file[1].as_str().unwrap()).unwrap();
        File::open(&path).unwrap().set_modified(UNIX_EPOCH + Duration::from_millis(1_700_000_000_250)).unwrap();
    }
}

fn tree(root: &Path, at: &str) -> Vec<(String, String)> {
    let mut names: Vec<String> = fs::read_dir(root.join(at)).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort_by(|left, right| jskit::text::compare(left, right));
    let inside = |name: String| {
        let path = if at.is_empty() { name } else { format!("{at}/{name}") };
        if !root.join(&path).is_dir() {
            let text = fs::read_to_string(root.join(&path)).unwrap();
            return vec![(path, re!(r"\n[0-9a-f]{24}\n$").replace(&text, "\n<자국>\n").into_owned())];
        }
        let inside = tree(root, &path);
        if inside.is_empty() { vec![(format!("{path}/"), String::new())] } else { inside }
    };
    names.into_iter().flat_map(inside).collect()
}

fn launched(case: &Value) -> Value {
    let folder = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(folder.path()).unwrap();
    let place = root.to_str().unwrap();
    let case: Value = js::parse(&js::stringify(case).replace("ROOT", place)).unwrap();
    plant(&root, &case["files"]);
    let (spec, options) = (given_spec(AgentKind::Agy, &case["spec"]), &case["options"]);
    let known_packs = options.get("knownPacks").map(|packs| serde_json::from_value(packs.clone()).unwrap()).unwrap_or_default();
    let isolated_home = options["isolatedHome"].as_str().map(str::to_owned);
    let agent = agy_agent(AgyAgentOptions { workspace: string(options, "workspace").to_owned(), known_packs, isolated_home });
    let refused = agent.validate(&spec).err().map(|error| error.message());
    let command = agent.command(&spec).unwrap();
    let mut made = tree(&root, "");
    made.retain(|(path, _)| !path.starts_with("packs/"));
    let rows = AgyTerminal.packs().unwrap().sync(&format!("{place}/home"), &spec.packs, &[]).unwrap();
    let rows = json!({ "rows": rows.rows, "created": rows.created, "removed": rows.removed });
    let out = json!({ "argv": command.argv, "cwd": command.cwd, "env": command.env });
    js::parse(&js::stringify(&json!({ "refused": refused, "out": out, "made": made, "rows": rows })).replace(place, "ROOT")).unwrap()
}

#[test]
fn 띄우는_명령과_작업_폴더와_훅의_말은_ts_와_같다() {
    korean();
    let golden = js::parse(include_str!("golden/launch.json")).unwrap();
    let mut wrong = Vec::new();
    let mut check = |name: String, got: Value, wanted: Option<&Value>| {
        let wanted = wanted.cloned().unwrap_or_default();
        if got != wanted {
            wrong.push(format!("[{name}]\n  받음 {got}\n  바람 {wanted}"));
        }
    };
    for (index, case) in golden.as_array().unwrap().iter().enumerate() {
        let name = |part: &str| format!("{} {index} {part}", string(case, "of"));
        match string(case, "of") {
            "command" => {
                let got = launched(case);
                for part in ["refused", "out", "made", "rows"] {
                    check(name(part), got[part].clone(), case.get(part));
                }
            }
            "payload" => {
                let payload = &case["payload"];
                check(name("call"), plain(AgyGate.call(payload)), case.get("call"));
                check(name("command"), plain(AgyGate.command(payload)), case.get("command"));
                check(name("edit"), plain(AgyHooks.edit(payload)), case.get("edit"));
                check(name("conversation"), plain(AgyHooks.conversation(payload)), case.get("conversation"));
            }
            "output" => {
                let decision: Option<GateDecision> = case.get("decision").map(|decision| serde_json::from_value(decision.clone()).unwrap());
                check(name(""), AgyGate.output(decision.as_ref()), case.get("out"));
            }
            "note" => {
                let note: Option<AgentHookNote> = case.get("note").map(|note| serde_json::from_value(note.clone()).unwrap());
                check(name("out"), plain(AgyHooks.after_edit(note.as_ref())), case.get("out"));
                check(name("inject"), plain(AgyHooks.inject(note.as_ref().map(|note| note.text.as_str()))), case.get("inject"));
            }
            "list" => check(name(""), plain(parse_agy_mcp_list(string(case, "text"))), case.get("out")),
            "token" => check(name(""), plain(agy_token_event(string(case, "line"), "c1", 77.0)), case.get("out")),
            other => panic!("모르는 갈래 {other}"),
        }
    }
    assert!(wrong.is_empty(), "{}개가 다르다\n{}", wrong.len(), wrong[..wrong.len().min(12)].join("\n"));
}
