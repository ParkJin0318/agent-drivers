#[path = "support/golden.rs"]
mod kit;

use std::rc::Rc;

use agent_claude::{ClaudeAgentOptions, ClaudeGate, ClaudeHooks, ClaudeLaunchSession, ClaudeTerminal, claude_command, claude_token_event};
use agent_core::{AgentGateDialect, AgentHookDialect, AgentHookNote, AgentSessionSpec, AgentTerminal, GateCommand, GateDecision};
use agent_protocol::AgentKind;
use kit::{Wrong, golden, object, string};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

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

fn launched(case: &Value) -> Value {
    let flags = case.get("flags").map(|flags| object(flags).clone());
    let options = ClaudeAgentOptions { flag_settings: flags.map(|flags| -> Rc<dyn Fn() -> _> { Rc::new(move || flags.clone()) }) };
    let session = case.get("open").map(|open| ClaudeLaunchSession { session_id: "새것".to_owned(), open: serde_json::from_value(open.clone()).unwrap() });
    let command = claude_command(&given_spec(AgentKind::Claude, &case["spec"]), &options, session.as_ref());
    json!({ "argv": command.argv, "cwd": command.cwd, "env": command.env })
}

#[test]
fn 띄우는_명령과_훅의_말은_ts_와_같다() {
    let mut wrong = Wrong::default();
    for (index, case) in golden("launch").iter().enumerate() {
        let name = format!("{} {index}", string(case, "of"));
        match string(case, "of") {
            "command" => wrong.check(&name, launched(case), case.get("out")),
            "payload" => {
                let payload = &case["payload"];
                wrong.check(format!("{name} call"), ClaudeGate.call(payload), case.get("call"));
                wrong.check(format!("{name} command"), ClaudeGate.command(payload), case.get("command"));
                wrong.check(format!("{name} edit"), ClaudeHooks.edit(payload), case.get("edit"));
                wrong.check(format!("{name} conversation"), ClaudeHooks.conversation(payload), case.get("conversation"));
            }
            "output" => {
                let decision: Option<GateDecision> = case.get("decision").map(|decision| serde_json::from_value(decision.clone()).unwrap());
                wrong.exact(&name, ClaudeGate.output(decision.as_ref()), case.get("out"));
            }
            "note" => {
                let note: Option<AgentHookNote> = case.get("note").map(|note| serde_json::from_value(note.clone()).unwrap());
                wrong.check(&name, ClaudeHooks.after_edit(note.as_ref()), case.get("out"));
                wrong.check(&name, ClaudeHooks.inject(note.as_ref().map(|note| note.text.as_str())), case.get("inject"));
            }
            "terminal" => {
                let home = tempfile::tempdir().unwrap();
                if let Some(source) = case.get("source") {
                    std::fs::write(home.path().join(".claude.json"), source.as_str().unwrap()).unwrap();
                }
                wrong.check(&name, ClaudeTerminal.has_mcp_server(home.path().to_str().unwrap(), "knowledge"), case.get("has"));
            }
            "words" => {
                wrong.check(&name, ClaudeTerminal.add_mcp_server("knowledge", &["/bin/acme".to_owned(), "knowledge".to_owned()]), case.get("add"));
                wrong.check(&name, ClaudeTerminal.remove_mcp_hint("knowledge"), case.get("hint"));
                wrong.check(&name, ClaudeTerminal.packs().is_some(), case.get("packs"));
            }
            "token" => wrong.check(&name, claude_token_event(string(case, "line")), case.get("out")),
            other => panic!("모르는 갈래 {other}"),
        }
    }
    wrong.done();
}

#[test]
fn 고친_파일의_알림은_그_자리에서_싣고_막을_것은_종료_코드_2로_알린다() {
    let payload = json!({ "session_id": "s", "agent_id": "a", "tool_input": { "file_path": "/repo/a.ts" } });
    assert_eq!(serde_json::to_value(ClaudeHooks.edit(&payload)).unwrap(), json!({ "path": "/repo/a.ts", "conversation": "s", "subagent": "a" }));
    assert_eq!(ClaudeHooks.edit(&json!({ "tool_input": {} })), None);
    assert_eq!(serde_json::to_value(ClaudeHooks.after_edit(None)).unwrap(), json!({ "code": 0 }));
    let blocking = ClaudeHooks.after_edit(Some(&AgentHookNote { text: "위반".to_owned(), blocking: true }));
    assert_eq!(serde_json::to_value(blocking).unwrap(), json!({ "code": 2, "stderr": "위반\n" }));
    let told = ClaudeHooks.after_edit(Some(&AgentHookNote { text: "알림".to_owned(), blocking: false }));
    let output: Value = serde_json::from_str(told.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(output, json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": "알림" } }));
    assert_eq!(told.deferred, None);
}

#[test]
fn 사용자_범위의_mcp_서버를_읽고_더할_인자를_낸다() {
    let home = tempfile::tempdir().unwrap();
    let place = home.path().to_str().unwrap();
    assert_eq!(ClaudeTerminal.has_mcp_server(place, "knowledge"), Some(false));
    std::fs::write(home.path().join(".claude.json"), json!({ "mcpServers": { "knowledge": {} } }).to_string()).unwrap();
    assert_eq!(ClaudeTerminal.has_mcp_server(place, "knowledge"), Some(true));
    let argv = ClaudeTerminal.add_mcp_server("knowledge", &["/bin/acme".to_owned()]);
    assert_eq!(argv, ["mcp", "add", "--scope", "user", "knowledge", "--", "/bin/acme"]);
    assert!(ClaudeTerminal.packs().is_none());
}
