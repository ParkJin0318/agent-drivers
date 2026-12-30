mod support;

use std::cell::Cell;
use std::rc::Rc;

use agent_core::{BROWSER_GATE_TOOL, GateDecision, GateEntry};
use agent_protocol::AgentKind;
use agent_session::GateHooks;
use jskit::value;
use serde_json::Value;
use support::{Seen, agents, gate_answer, korean, matches};

fn gate_call(agent: AgentKind, payload: Value) -> Option<Value> {
    agents().get(agent).unwrap().gate().call(&payload).map(|call| value!(call))
}

fn agy_call(name: &str, args: Value, cwd: Option<&str>) -> Option<Value> {
    let mut payload = value!({ "hookEventName": "PreToolUse", "toolCall": { "name": name, "args": args } });
    if let Some(cwd) = cwd {
        payload["cwd"] = cwd.into();
    }
    gate_call(AgentKind::Agy, payload)
}

fn tool_name(agent: AgentKind, name: &str) -> String {
    agents().get(agent).unwrap().gate().tool_name(name)
}

fn hook_output(agent: AgentKind, decision: Option<GateDecision>) -> Value {
    agents().get(agent).unwrap().gate().output(decision.as_ref())
}

#[test]
fn claude_이름_입력_폴더를_그대로_쓴다() {
    korean();
    assert_eq!(
        gate_call(AgentKind::Claude, value!({ "tool_name": "Bash", "tool_input": { "command": "ls" }, "cwd": "/w", "tool_use_id": "t" })),
        Some(value!({ "toolName": "Bash", "input": { "command": "ls" }, "cwd": "/w" }))
    );
    assert_eq!(
        gate_call(AgentKind::Claude, value!({ "tool_name": "mcp__jira__add_comment" })),
        Some(value!({ "toolName": "mcp__jira__add_comment", "input": {} }))
    );
}

#[test]
fn claude_이름이_없으면_읽지_못한_것이다() {
    korean();
    assert_eq!(gate_call(AgentKind::Claude, value!({ "tool_input": {} })), None);
    assert_eq!(gate_call(AgentKind::Claude, value!("not json")), None);
}

#[test]
fn agy_셸_run_command_의_commandline_돌고_있는_셸에_넣는_send_command_input_의_input_도_셸_판정을_받는다() {
    korean();
    assert_eq!(
        agy_call("run_command", value!({ "CommandLine": "gh pr comment 1 -b x", "Cwd": "/repo", "toolSummary": "요약" }), Some("/ws")),
        Some(value!({ "toolName": "Bash", "input": { "command": "gh pr comment 1 -b x" }, "cwd": "/repo" }))
    );
    assert_eq!(
        agy_call("send_command_input", value!({ "Input": "y\n" }), Some("/ws")),
        Some(value!({ "toolName": "Bash", "input": { "command": "y\n" }, "cwd": "/ws" }))
    );
}

#[test]
fn agy_찾기_grep_search_는_grep_find_by_name_은_glob_이고_경로를_싣는다() {
    korean();
    assert_eq!(
        agy_call("grep_search", value!({ "Query": "회의", "SearchPath": "/v/wiki" }), None),
        Some(value!({ "toolName": "Grep", "input": { "pattern": "회의", "path": "/v/wiki" } }))
    );
    assert_eq!(
        agy_call("find_by_name", value!({ "Pattern": "*.html", "SearchDirectory": "/v/wiki" }), None),
        Some(value!({ "toolName": "Glob", "input": { "pattern": "*.html", "path": "/v/wiki" } }))
    );
    assert_eq!(agy_call("grep_search", value!({ "Query": "x" }), None), Some(value!({ "toolName": "Grep", "input": { "pattern": "x" } })));
}

#[test]
fn agy_mcp_는_mcp_서버_도구_로_맞추고_agy_가_얹는_toolsummary_는_뺀다() {
    korean();
    assert_eq!(
        agy_call("mcp_turn_update_plan", value!({ "advance": true, "toolSummary": "x" }), None),
        Some(value!({ "toolName": "mcp__turn__update_plan", "input": { "advance": true } }))
    );
    assert_eq!(
        agy_call("mcp_slack_send_message", value!({ "text": "hi" }), None),
        Some(value!({ "toolName": "mcp__slack__send_message", "input": { "text": "hi" } }))
    );
}

#[test]
fn agy_브라우저_도구는_따로_가른다() {
    korean();
    assert_eq!(agy_call("browser_click", value!({ "selector": "#a" }), None).unwrap()["toolName"], BROWSER_GATE_TOOL);
    assert_eq!(tool_name(AgentKind::Agy, "browser_navigate"), BROWSER_GATE_TOOL);
    assert_eq!(tool_name(AgentKind::Agy, "view_file"), "view_file");
    assert_eq!(tool_name(AgentKind::Claude, "Bash"), "Bash");
}

#[test]
fn agy_도구_호출이_없으면_읽지_못한_것이다() {
    korean();
    assert_eq!(gate_call(AgentKind::Agy, value!({ "hookEventName": "PreToolUse" })), None);
}

#[test]
fn claude_는_hookspecificoutput_의_ask_deny_끼어들지_않으면_빈_오브젝트() {
    korean();
    assert_eq!(
        hook_output(AgentKind::Claude, Some(GateDecision::ask("발신"))),
        value!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "ask", "permissionDecisionReason": "발신" } })
    );
    assert_eq!(
        hook_output(AgentKind::Claude, Some(GateDecision::deny("막음"))),
        value!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "막음" } })
    );
    assert_eq!(hook_output(AgentKind::Claude, None), value!({}));
}

#[test]
fn agy_는_decision_의_force_ask_deny_끼어들지_않으면_아무것도_내지_않는다() {
    korean();
    assert_eq!(hook_output(AgentKind::Agy, Some(GateDecision::ask("발신"))), value!({ "decision": "force_ask", "reason": "발신" }));
    assert_eq!(hook_output(AgentKind::Agy, Some(GateDecision::deny("막음"))), value!({ "decision": "deny", "reason": "막음" }));
    assert_eq!(hook_output(AgentKind::Agy, None), Value::Null);
}

#[test]
fn 건_열쇠의_판정으로_답하고_물은_호출은_그_사유와_함께_알린다() {
    korean();
    let hooks = GateHooks::new();
    let asked = Seen::new();
    let seen = asked.clone();
    let mut entry = GateEntry::new(|call| (call.tool_name == "Bash").then(|| GateDecision::ask("발신")));
    entry.asked = Some(Rc::new(move |call, reason| seen.push((call.tool_name.clone(), reason.to_string()))));
    hooks.register("k", entry);
    assert_eq!(gate_answer(&hooks, "k", AgentKind::Claude, value!({ "tool_name": "Read", "tool_input": {} })), value!({}));
    assert_eq!(
        gate_answer(&hooks, "k", AgentKind::Agy, value!({ "toolCall": { "name": "run_command", "args": { "CommandLine": "gh pr comment" } } })),
        value!({ "decision": "force_ask", "reason": "발신" })
    );
    assert_eq!(asked.all(), [("Bash".to_string(), "발신".to_string())]);
}

#[test]
fn 모르는_열쇠_읽지_못한_입력_던진_판정은_묻는다_브라우저_도구는_판정_없이_묻는다() {
    korean();
    let hooks = GateHooks::new();
    let judged = Rc::new(Cell::new(0));
    let count = judged.clone();
    hooks.register(
        "broken",
        GateEntry::new(move |_| {
            count.set(count.get() + 1);
            panic!("boom")
        }),
    );
    let ask = |key: &str, payload: Value, field: &str| {
        gate_answer(&hooks, key, AgentKind::Claude, payload)["hookSpecificOutput"][field].as_str().unwrap().to_string()
    };
    assert!(ask("nope", value!({ "tool_name": "Bash" }), "permissionDecisionReason").contains("찾지 못해"));
    assert!(ask("broken", value!({}), "permissionDecisionReason").contains("읽지 못해"));
    assert_eq!(ask("broken", value!({ "tool_name": "Bash", "tool_input": {} }), "permissionDecision"), "ask");
    let browser = gate_answer(&hooks, "broken", AgentKind::Agy, value!({ "toolCall": { "name": "browser_click", "args": {} } }));
    assert!(matches(&browser, &value!({ "decision": "force_ask" })), "{browser}");
    assert_eq!(judged.get(), 1);
}

#[test]
fn 뗀_열쇠는_모르는_열쇠다_같은_열쇠를_다시_건_뒤의_옛_해제는_새_항목을_떼지_않는다() {
    korean();
    let hooks = GateHooks::new();
    let off = hooks.register("k", GateEntry::new(|_| None));
    let off_new = hooks.register("k", GateEntry::new(|_| Some(GateDecision::deny("새 것"))));
    off();
    let view = || gate_answer(&hooks, "k", AgentKind::Agy, value!({ "toolCall": { "name": "view_file", "args": {} } }));
    assert_eq!(view(), value!({ "decision": "deny", "reason": "새 것" }));
    off_new();
    assert_eq!(view()["decision"], "force_ask");
}
