mod support;

use std::cell::{Cell, RefCell};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::rc::Rc;

use agent_core::{
    AgentDefinition, AgentError, AgentErrorCode, AgentMcpServer, AgentSessionSpec, GateDecision, GateKind, PromptInput, SessionClose, SessionOpen, ToolExtras,
    agent_error_code, create_tool_server, tool, tool_text, tool_with,
};
use agent_local::{LocalAgentOptions, LocalModelServers, LocalModelServersInit, ModelEndpoint, ModelLaunch, local_agent};
use agent_protocol::{AgentKind, PermissionDecision, PermissionRequest, SESSION_MODE};
use agent_session::testing::{until, until_within};
use agent_session::{
    AgentSession, AgentSessionInit, BareSpec, McpHttpEndpoints, ObservedTool, ProbeInput, SessionClaims, SessionEvent, SessionHooks, observe_session,
    probe_agent_options,
};
use httpkit::{Address, Response, bind, handler};
use jskit::rt::{self, Deferred};
use jskit::{Result, re, text};
use serde::Deserialize;
use serde_json::{Value, json};
use support::fake_openai::{FakeError, FakeOpenAI, FakeTurn, FakeUsage, call};

type Decide = Rc<dyn Fn(&PermissionRequest) -> PermissionDecision>;

fn choose(option: &str, feedback: Option<&str>) -> Decide {
    let decision = PermissionDecision::Selected { option_id: option.to_owned(), feedback: feedback.map(str::to_owned) };
    Rc::new(move |_| decision.clone())
}

fn allow() -> Decide {
    choose("allow", None)
}

struct Rig {
    folder: tempfile::TempDir,
    fake: Rc<FakeOpenAI>,
    data: String,
    cwd: String,
    definition: Rc<dyn AgentDefinition>,
    spec: AgentSessionSpec,
    opened: Cell<usize>,
}

struct Live {
    session: Rc<AgentSession>,
    updates: Rc<RefCell<Vec<Value>>>,
    asked: Rc<RefCell<Vec<PermissionRequest>>>,
}

fn servers() -> Rc<LocalModelServers> {
    LocalModelServers::new(LocalModelServersInit::default())
}

fn rig(turns: Vec<FakeTurn>) -> Rig {
    let fake = FakeOpenAI::new();
    fake.script(turns);
    let folder = tempfile::Builder::new().prefix("acme-local-").tempdir().unwrap();
    let data = folder.path().to_str().unwrap().to_owned();
    let cwd = format!("{data}/repo");
    fs::create_dir(&cwd).unwrap();
    let base = fake.base.clone();
    let definition = local_agent(LocalAgentOptions {
        data_directory: data.clone(),
        endpoint: Some(Rc::new(move || Some(base.clone()))),
        servers: Some(servers()),
        fetcher: Some(fake.fetcher()),
    });
    let mut spec = AgentSessionSpec::new(AgentKind::Local, cwd.clone(), "");
    spec.env = [("HOME".to_owned(), data.clone()), ("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())].into_iter().collect();
    Rig { folder, fake, data, cwd, definition, spec, opened: Cell::new(0) }
}

impl Rig {
    fn start(&self, decide: Decide, open: Option<SessionOpen>) -> Live {
        self.opened.set(self.opened.get() + 1);
        let mut init = AgentSessionInit::new(format!("local-{}", self.opened.get()), self.definition.clone(), self.spec.clone());
        init.open = open;
        init.claims = Some(SessionClaims::new(|_| Ok(false)));
        let session = AgentSession::new(init);
        let (updates, asked) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
        let (kept, requests, own) = (updates.clone(), asked.clone(), Rc::downgrade(&session));
        session.listen(move |event| match event {
            SessionEvent::Update { update } => kept.borrow_mut().push(json!(update)),
            SessionEvent::Permission { request_id, request } => {
                requests.borrow_mut().push(request.clone());
                own.upgrade().unwrap().respond(request_id, decide(request));
            }
            _ => {}
        });
        session.start().unwrap();
        Live { session, updates, asked }
    }

    fn tool_names(&self, index: usize) -> Vec<String> {
        self.functions(index).iter().map(|entry| word(&entry["name"])).collect()
    }

    fn functions(&self, index: usize) -> Vec<Value> {
        self.fake.request(index)["tools"].as_array().unwrap().iter().map(|entry| entry["function"].clone()).collect()
    }

    fn function(&self, index: usize, name: &str) -> Value {
        self.functions(index).into_iter().find(|entry| entry["name"] == name).unwrap_or(Value::Null)
    }

    fn tool_messages(&self) -> Vec<Value> {
        self.fake.last_messages().into_iter().filter(|message| message["role"] == "tool").collect()
    }

    fn last_tool(&self) -> Value {
        self.tool_messages().last().cloned().unwrap_or(Value::Null)
    }
}

fn word(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn say(text: &str) -> PromptInput {
    PromptInput::text(text)
}

fn kinds(updates: &[Value]) -> Vec<String> {
    updates.iter().map(|update| word(&update["kind"])).collect()
}

impl Live {
    fn tool_updates(&self, id: &str) -> Vec<Value> {
        let updates = self.updates.borrow();
        updates.iter().filter(|update| update["kind"] == "toolCall" && update["update"]["toolCallId"] == id).map(|update| update["update"].clone()).collect()
    }

    fn statuses(&self, id: &str) -> Vec<String> {
        self.tool_updates(id).iter().map(|update| word(&update["status"])).collect()
    }

    fn texts(&self, kind: &str) -> String {
        self.updates.borrow().iter().filter(|update| update["kind"] == kind).map(|update| word(&update["text"])).collect()
    }

    fn asked_tools(&self) -> Vec<String> {
        self.asked.borrow().iter().map(|request| request.tool_name.clone()).collect()
    }

    async fn ready(&self) {
        self.session.opened().await.unwrap();
        until(|| self.session.is_ready()).await.unwrap();
    }
}

#[test]
fn 글로만_답하는_턴_생각과_글이_흐르고_기록에서_같은_대화를_되살린다() {
    rt::run(async {
        let rig = rig(vec![FakeTurn {
            reasoning: Some("인사에 답한다".to_owned()),
            text: Some("안녕하세요".to_owned()),
            usage: Some(FakeUsage { prompt: 120, completion: 8 }),
            ..Default::default()
        }]);
        let live = rig.start(allow(), None);
        let result = live.session.prompt(say("안녕")).await.unwrap();
        assert_eq!(json!(result), json!({ "stopReason": "end_turn", "usage": { "inputTokens": 120, "outputTokens": 8, "totalTokens": 128 } }));
        assert_eq!(live.texts("thought"), "인사에 답한다");
        assert_eq!(live.texts("agentText"), "안녕하세요");
        assert!(live.updates.borrow().contains(&json!({ "kind": "usage", "used": 128, "size": 32_768 })));
        let request = rig.fake.request(0);
        assert_eq!(request["chat_template_kwargs"], json!({ "enable_thinking": true }));
        assert_eq!(request["model"], json!(rig.fake.models.borrow()[0]));
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert!(!word(&messages[0]["content"]).contains(&rig.cwd));
        assert_eq!(messages[1]["role"], "user");
        let content = word(&messages[1]["content"]);
        assert!(content.starts_with("<환경>"));
        assert!(content.contains(&format!("- 작업 폴더: {}", rig.cwd)));
        assert!(content.ends_with("</환경>\n\n안녕"));
        assert_eq!(rig.tool_names(0), ["Read", "Write", "Edit", "Bash", "Grep", "Glob"]);

        let store = rig.definition.sessions(&rig.data);
        let session_id = live.session.session_id().unwrap();
        let listed = store.list(&rig.cwd, None).unwrap();
        assert_eq!(listed.len(), 1);
        let listed = json!(listed[0]);
        assert_eq!((&listed["sessionID"], &listed["title"], &listed["cwd"]), (&json!(session_id), &json!("안녕"), &json!(rig.cwd)));
        let replay: Vec<Value> = store.read(&session_id, &rig.cwd).unwrap().unwrap().iter().map(|update| json!(update)).collect();
        assert_eq!(kinds(&replay), ["userText", "thought", "agentText"]);
        assert!(store.rename(&session_id, &rig.cwd, "첫 인사").unwrap());
        assert_eq!(json!(store.info(&session_id, &rig.cwd).unwrap().unwrap())["title"], "첫 인사");
        live.session.terminate_now();
    });
}

#[test]
fn 모델_생각_모드는_설정으로_바꾸고_생각을_끄면_요청에_실린다() {
    rt::run(async {
        let rig = rig(vec![FakeTurn::text("네")]);
        *rig.fake.models.borrow_mut() = vec!["a.gguf".to_owned(), "b.gguf".to_owned()];
        let live = rig.start(allow(), None);
        live.ready().await;
        let modes: Vec<String> = live.session.modes().into_iter().map(|mode| mode.id).collect();
        assert_eq!(modes, [SESSION_MODE.default, SESSION_MODE.accept_edits, SESSION_MODE.plan, SESSION_MODE.bypass]);
        live.session.set_config("model", "b.gguf").await.unwrap();
        live.session.set_config("thinking", "off").await.unwrap();
        live.session.set_config("mode", SESSION_MODE.plan).await.unwrap();
        assert_eq!(live.session.mode().as_deref(), Some(SESSION_MODE.plan));
        live.session.prompt(say("계획만")).await.unwrap();
        assert_eq!(rig.fake.request(0)["model"], "b.gguf");
        assert_eq!(rig.fake.request(0)["chat_template_kwargs"], json!({ "enable_thinking": false }));
        assert!(word(&rig.fake.last_messages().last().unwrap()["content"]).contains("계획 모드"));
        assert!(live.session.set_config("model", "없는.gguf").await.unwrap_err().find::<AgentError>().is_some());
        live.session.terminate_now();
    });
}

struct ToolLines(Rc<RefCell<Vec<String>>>);

impl SessionHooks for ToolLines {
    fn tool_ended(&self, tool: ObservedTool) -> Result<()> {
        let kind = tool.kind.map(|kind| kind.as_str()).unwrap_or("undefined");
        self.0.borrow_mut().push(format!("toolEnded:{kind}:{}:{}", tool.failed, tool.result.unwrap_or_default()));
        Ok(())
    }
}

#[test]
fn 셸_명령은_권한을_묻고_허용하면_실행해_그_출력을_모델에_돌려준다() {
    rt::run(async {
        let rig = rig(vec![FakeTurn::calls(vec![call("c1", "Bash", json!({ "command": "echo 3 passed" }))]), FakeTurn::text("통과했습니다")]);
        let live = rig.start(allow(), None);
        let lines = Rc::new(RefCell::new(Vec::new()));
        observe_session(&live.session, Rc::new(ToolLines(lines.clone())));
        let result = live.session.prompt(say("테스트 돌려")).await.unwrap();
        assert_eq!(json!(result)["stopReason"], "end_turn");
        {
            let asked = live.asked.borrow();
            assert_eq!(asked.len(), 1);
            assert_eq!(json!(asked[0].kind), "execute");
            assert_eq!(rig.definition.gate().command(&asked[0].input).as_deref(), Some("echo 3 passed"));
            assert_eq!(asked[0].options.iter().map(|option| option.kind.as_str()).collect::<Vec<_>>(), ["allow_once", "allow_always", "reject_once"]);
        }
        assert_eq!(live.statuses("c1"), ["pending", "pending", "in_progress", "completed"]);
        assert_eq!(live.tool_updates("c1")[0], json!({ "toolCallId": "c1", "name": "Bash", "title": "Bash", "kind": "execute", "status": "pending" }));
        assert_eq!(*lines.borrow(), ["toolEnded:execute:false:3 passed"]);
        assert_eq!(rig.last_tool(), json!({ "role": "tool", "tool_call_id": "c1", "content": "3 passed" }));
        live.session.terminate_now();
    });
}

#[test]
fn 이_세션에서_허용하면_같은_도구는_다시_묻지_않고_거부하면_그_말이_모델에_간다() {
    rt::run(async {
        let first = rig(vec![
            FakeTurn::calls(vec![call("c1", "Bash", json!({ "command": "echo one" }))]),
            FakeTurn::calls(vec![call("c2", "Bash", json!({ "command": "echo two" }))]),
            FakeTurn::text("끝"),
        ]);
        let live = first.start(choose("allow-session", None), None);
        live.session.prompt(say("두 번")).await.unwrap();
        assert_eq!(live.asked.borrow().len(), 1);
        assert_eq!(first.last_tool()["content"], "two");
        live.session.terminate_now();

        let second = rig(vec![FakeTurn::calls(vec![call("c3", "Bash", json!({ "command": "echo no" }))]), FakeTurn::text("알겠습니다")]);
        let denied = second.start(choose("reject", Some("다른 방법으로 해")), None);
        denied.session.prompt(say("해봐")).await.unwrap();
        assert!(word(&second.last_tool()["content"]).contains("다른 방법으로 해"));
        denied.session.terminate_now();
    });
}

#[test]
fn 계획_모드는_편집을_묻지_않고_막고_편집_허용_모드는_묻지_않고_고친다() {
    rt::run(async {
        let rig = rig(vec![
            FakeTurn::calls(vec![call("w1", "Write", json!({ "file_path": "plan.txt", "content": "x" }))]),
            FakeTurn::text("계획입니다"),
            FakeTurn::calls(vec![call("e1", "Edit", json!({ "file_path": "note.txt", "old_string": "old", "new_string": "new" }))]),
            FakeTurn::text("고쳤습니다"),
        ]);
        let note = format!("{}/note.txt", rig.cwd);
        fs::write(&note, "an old line\n").unwrap();
        let live = rig.start(allow(), None);
        live.ready().await;
        live.session.set_config("mode", SESSION_MODE.plan).await.unwrap();
        live.session.prompt(say("계획 세워")).await.unwrap();
        assert!(live.asked.borrow().is_empty());
        assert!(!Path::new(&rig.cwd).join("plan.txt").exists());
        assert!(word(&rig.last_tool()["content"]).contains("계획 모드"));
        assert_eq!(live.statuses("w1").last().map(String::as_str), Some("failed"));

        live.session.set_config("mode", SESSION_MODE.accept_edits).await.unwrap();
        live.session.prompt(say("고쳐")).await.unwrap();
        assert!(live.asked.borrow().is_empty());
        assert_eq!(fs::read_to_string(&note).unwrap(), "an new line\n");
        let edit = &live.tool_updates("e1")[1];
        assert_eq!((&edit["kind"], &edit["title"]), (&json!("edit"), &json!("Edit note.txt")));
        assert_eq!(edit["diffs"], json!([{ "path": note, "oldText": "old", "newText": "new" }]));
        live.session.terminate_now();
    });
}

#[test]
fn 관문이_막으면_실행하지_않고_물으라_하면_권한_건너뛰기_모드에서도_까닭을_달아_묻는다() {
    rt::run(async {
        let mut rig = rig(vec![
            FakeTurn::calls(vec![call("g1", "Bash", json!({ "command": "rm -rf build" })), call("g2", "Bash", json!({ "command": "echo send" }))]),
            FakeTurn::text("끝"),
        ]);
        rig.spec.skip_permissions = true;
        rig.spec.gate = Some(Rc::new(|call| {
            let command = call.input.get("command").and_then(Value::as_str).unwrap_or_default();
            if command.starts_with("rm ") {
                return Some(GateDecision { kind: GateKind::Deny, reason: "지우기는 막습니다".to_owned() });
            }
            command.starts_with("echo send").then(|| GateDecision { kind: GateKind::Ask, reason: "발신입니다".to_owned() })
        }));
        let live = rig.start(choose("reject", None), None);
        live.session.opened().await.unwrap();
        assert_eq!(live.session.mode().as_deref(), Some(SESSION_MODE.bypass));
        live.session.prompt(say("보내")).await.unwrap();
        {
            let asked = live.asked.borrow();
            assert_eq!(asked.len(), 1);
            assert_eq!(asked[0].guard_reason.as_deref(), Some("발신입니다"));
            assert_eq!(asked[0].options.iter().map(|option| option.kind.as_str()).collect::<Vec<_>>(), ["allow_once", "reject_once"]);
        }
        let tools = rig.tool_messages();
        assert_eq!(tools.iter().map(|message| word(&message["tool_call_id"])).collect::<Vec<_>>(), ["g1", "g2"]);
        assert_eq!(tools[0]["content"], "지우기는 막습니다");
        live.session.terminate_now();
    });
}

#[test]
fn 깨진_인자와_없는_도구는_실행하지_않고_그_까닭을_모델에_돌려준다() {
    rt::run(async {
        let rig = rig(vec![FakeTurn::calls(vec![call("b1", "Read", json!("{not json")), call("b2", "Teleport", json!({}))]), FakeTurn::text("다시 할게요")]);
        let live = rig.start(allow(), None);
        live.session.prompt(say("읽어")).await.unwrap();
        assert!(live.asked.borrow().is_empty());
        let tools = rig.tool_messages();
        assert!(word(&tools[0]["content"]).contains("JSON"));
        assert!(word(&tools[1]["content"]).contains("없는 도구입니다: Teleport"));
        live.session.terminate_now();
    });
}

#[derive(Deserialize)]
struct EchoArgs {
    text: String,
}

#[derive(Deserialize)]
struct NoArgs {}

fn serve_mcp(rig: &Rig, endpoints: &Rc<McpHttpEndpoints>) {
    let endpoints = endpoints.clone();
    rig.fake.route("http://mcp.invalid", move |request| {
        let endpoints = endpoints.clone();
        async move { endpoints.handle(request).await }
    });
}

fn endpoints() -> Rc<McpHttpEndpoints> {
    McpHttpEndpoints::new(|| Some("http://mcp.invalid".to_owned()))
}

#[test]
fn 앱이_실은_mcp_도구를_모델에_내놓고_허용하면_부른다() {
    rt::run(async {
        let endpoints = endpoints();
        let echo = tool("echo", "되돌려 말한다", zodlite::shape! { "text": zodlite::string() }, |args: EchoArgs| async move {
            Ok(tool_text(format!("echo: {}", args.text)))
        });
        let mcp_servers: Vec<AgentMcpServer> = endpoints.register("local-mcp", &[create_tool_server("demo", vec![echo])], None);
        let mut rig = rig(vec![FakeTurn::calls(vec![call("m1", "mcp__demo__echo", json!({ "text": "hi" }))]), FakeTurn::text("됐습니다")]);
        rig.spec.mcp_servers = mcp_servers;
        serve_mcp(&rig, &endpoints);
        let live = rig.start(allow(), None);
        live.session.prompt(say("불러")).await.unwrap();
        assert!(rig.tool_names(0).contains(&"mcp__demo__echo".to_owned()));
        assert_eq!(live.asked_tools(), ["mcp__demo__echo"]);
        assert_eq!(rig.last_tool()["content"], "echo: hi");
        live.session.terminate_now();
        endpoints.unregister("local-mcp");
    });
}

#[test]
fn mcp_도구가_컨텍스트의_1할을_넘으면_이름만_내놓고_toolsearch_로_정의를_읽고_calltool_로_부른다_도구_목록은_바뀌지_않는다() {
    rt::run(async {
        let endpoints = endpoints();
        let tools = vec![
            tool("echo", format!("되돌려 말한다. {}", "말".repeat(2_500)), zodlite::shape! { "text": zodlite::string() }, |args: EchoArgs| async move {
                Ok(tool_text(format!("echo: {}", args.text)))
            }),
            tool_with("pin", "고정해 둔다", zodlite::shape! {}, ToolExtras { always_load: true, ..Default::default() }, |_: NoArgs| async {
                Ok(tool_text("pinned"))
            }),
        ];
        let mut rig = rig(vec![
            FakeTurn::calls(vec![call("q1", "ToolSearch", json!({ "query": "select:mcp__demo__echo" }))]),
            FakeTurn::calls(vec![call("m1", "CallTool", json!({ "name": "mcp__demo__echo", "arguments": { "text": "hi" } }))]),
            FakeTurn::calls(vec![call("m2", "CallTool", json!({ "name": "mcp__demo__echo", "arguments": "{\"text\":\"again\"}" }))]),
            FakeTurn::text("됐습니다"),
        ]);
        rig.spec.mcp_servers = endpoints.register("local-defer", &[create_tool_server("demo", tools)], None);
        rig.fake.context_size.set(20_000);
        serve_mcp(&rig, &endpoints);
        let live = rig.start(allow(), None);
        live.session.prompt(say("불러")).await.unwrap();
        let first = rig.tool_names(0);
        for name in ["ToolSearch", "CallTool", "mcp__demo__pin"] {
            assert!(first.contains(&name.to_owned()), "{name}");
        }
        assert!(!first.contains(&"mcp__demo__echo".to_owned()));
        for index in [1, 2, 3] {
            assert_eq!(rig.tool_names(index), first);
        }
        let search = word(&rig.function(0, "ToolSearch")["description"]);
        assert!(search.contains("mcp__demo__echo"));
        assert!(!search.contains("mcp__demo__pin"));
        assert_eq!(live.statuses("q1").last().map(String::as_str), Some("completed"));
        let request = rig.fake.request(1);
        let definition = word(&request["messages"].as_array().unwrap().iter().find(|message| message["role"] == "tool").unwrap()["content"]);
        assert!(definition.contains("## mcp__demo__echo"));
        assert!(definition.contains("인자 스키마:"));
        assert_eq!(live.asked_tools(), ["mcp__demo__echo", "mcp__demo__echo"]);
        let called = live.tool_updates("m1").into_iter().find(|update| update.get("rawInput").is_some()).unwrap();
        assert_eq!((&called["name"], &called["rawInput"]), (&json!("mcp__demo__echo"), &json!({ "text": "hi" })));
        assert_eq!(rig.last_tool()["content"], "echo: again");
        live.session.terminate_now();
        endpoints.unregister("local-defer");
    });
}

#[test]
fn 스킬_팩은_skill_도구로_싣고_부르면_묻지_않고_본문을_읽어_준다() {
    rt::run(async {
        let folder = tempfile::tempdir().unwrap();
        let pack = folder.path().join("my-pack");
        support::plant(
            &pack,
            &json!({
                ".claude-plugin/plugin.json": "{\"name\":\"my-pack\"}",
                "skills/deploy/SKILL.md": "---\nname: deploy\ndescription: >-\n  배포 절차를 따른다 — 길게 설명하는 뒷부분\n---\n\n# 배포\n\n1. 빌드한다\n",
            }),
        );
        let mut rig = rig(vec![FakeTurn::calls(vec![call("s1", "Skill", json!({ "skill": "my-pack:deploy" }))]), FakeTurn::text("읽었습니다")]);
        rig.spec.packs = vec![pack.to_str().unwrap().to_owned()];
        let live = rig.start(allow(), None);
        live.session.prompt(say("배포해")).await.unwrap();
        assert!(word(&rig.function(0, "Skill")["description"]).contains("my-pack:deploy: 배포 절차를 따른다"));
        assert!(live.asked.borrow().is_empty());
        assert!(word(&rig.last_tool()["content"]).contains("1. 빌드한다"));
        live.session.terminate_now();
    });
}

#[test]
fn 턴을_멈추면_흐르던_글까지_남기고_cancelled_로_끝나며_다음_턴은_그대로_이어진다() {
    rt::run(async {
        let hold = Deferred::new();
        let rig =
            rig(vec![FakeTurn { text: Some("길게 말하는 중입니다".to_owned()), hold: Some(hold.clone()), ..Default::default() }, FakeTurn::text("다음 답")]);
        let live = rig.start(allow(), None);
        let running = rt::start({
            let session = live.session.clone();
            async move { json!(session.prompt(say("길게")).await.unwrap()) }
        });
        until(|| !live.texts("agentText").is_empty()).await.unwrap();
        live.session.cancel();
        let result = running.wait().await;
        hold.resolve(());
        assert_eq!(result["stopReason"], "cancelled");
        let session_id = live.session.session_id().unwrap();
        let replay: Vec<Value> = rig.definition.sessions(&rig.data).read(&session_id, &rig.cwd).unwrap().unwrap().iter().map(|update| json!(update)).collect();
        assert_eq!(kinds(&replay), ["userText", "agentText", "interrupted"]);
        assert_eq!(json!(live.session.prompt(say("이어서")).await.unwrap())["stopReason"], "end_turn");
        let roles: Vec<String> = rig.fake.last_messages().iter().map(|message| word(&message["role"])).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        live.session.terminate_now();
    });
}

#[test]
fn 이어_열면_지난_대화를_다시_보여주고_다음_요청에_지난_메시지를_싣는다() {
    rt::run(async {
        let rig = rig(vec![FakeTurn::text("처음 답"), FakeTurn::text("둘째 답")]);
        let first = rig.start(allow(), None);
        first.session.prompt(say("처음")).await.unwrap();
        let session_id = first.session.session_id().unwrap();
        first.session.shutdown(SessionClose::default()).await;

        let second = rig.start(allow(), Some(SessionOpen::Resume { session_id, replay: true }));
        second.session.opened().await.unwrap();
        let shown: Vec<String> = second
            .updates
            .borrow()
            .iter()
            .filter(|update| update["kind"] == "userText" || update["kind"] == "agentText")
            .map(|update| word(&update["text"]))
            .collect();
        assert_eq!(shown, ["처음", "처음 답"]);
        second.session.prompt(say("둘째")).await.unwrap();
        let sent: Vec<String> = rig.fake.last_messages()[1..]
            .iter()
            .map(|message| re!(r"^<환경>[\s\S]*?</환경>\n\n").replace(&word(&message["content"]), "").into_owned())
            .collect();
        assert_eq!(sent, ["처음", "처음 답", "둘째"]);
        second.session.terminate_now();
    });
}

#[test]
fn 컨텍스트가_차면_앞선_출력을_줄이고_서버가_넘쳤다고_하면_줄여서_다시_묻는다() {
    rt::run(async {
        let overflow = json!({ "error": { "code": 400, "type": "exceed_context_size_error", "message": "the request exceeds the available context size", "n_ctx": 4_000 } });
        let rig = rig(vec![
            FakeTurn::calls(vec![call("big", "Bash", json!({ "command": "printf 'abcdefghij%.0s' $(seq 1 1500)" }))]),
            FakeTurn::text("많네요"),
            FakeTurn { error: Some(FakeError { status: 400, body: overflow }), ..Default::default() },
            FakeTurn::text("줄였습니다"),
        ]);
        rig.fake.context_size.set(4_000);
        let live = rig.start(allow(), None);
        live.session.prompt(say("길게 출력해")).await.unwrap();
        assert!(text::len(&word(&rig.last_tool()["content"])) > 10_000);
        let result = live.session.prompt(say("요약해")).await.unwrap();
        assert_eq!(json!(result)["stopReason"], "end_turn");
        assert_eq!(rig.fake.requests.borrow().len(), 4);
        assert!(live.updates.borrow().iter().any(|update| update["kind"] == "compaction"));
        assert!(text::len(&word(&rig.last_tool()["content"])) < 1_000);
        live.session.terminate_now();
        assert!(rig.folder.path().exists());
    });
}

#[test]
fn 모델_목록을_묻는_것만으로는_서버를_띄우지_않는다_꺼져_있으면_실행_명령의_이름을_모델로_낸다() {
    rt::run(async {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_str().unwrap().to_owned();
        let definition = local_agent(LocalAgentOptions {
            data_directory: data.clone(),
            endpoint: Some(Rc::new(|| Some("http://127.0.0.1:9/v1".to_owned()))),
            servers: Some(servers()),
            fetcher: None,
        });
        let env = [("PATH".to_owned(), String::new())].into_iter().collect();
        let spec = BareSpec { cwd: data, env, executable: "/opt/models/qwen-launch".to_owned() };
        let options = probe_agent_options(ProbeInput { definition, spec, connection: None, timeout_ms: None }).await.unwrap();
        let options = json!(options);
        let model = options["configOptions"].as_array().unwrap().iter().find(|option| option["category"] == "model").unwrap();
        assert_eq!(model["options"].as_array().unwrap().iter().map(|choice| word(&choice["value"])).collect::<Vec<_>>(), ["qwen-launch"]);
        assert!(options["modes"].as_array().unwrap().iter().any(|mode| mode["id"] == SESSION_MODE.bypass));
    });
}

#[test]
#[ignore = "아래 시험이 가짜 모델 서버로 띄우는 들머리다"]
fn 가짜_모델_서버() {
    let Some(port) = std::env::var("FAKE_PORT").ok().and_then(|port| port.parse().ok()) else { return };
    rt::run(async move {
        let _server = bind(Address::loopback(port), handler(|_| async { Response::json(200, &json!({ "data": [{ "id": "m" }] })) })).unwrap();
        rt::sleep(60_000).await;
    });
}

#[test]
fn 서버가_꺼져_있으면_실행_명령으로_띄우고_다_쓰면_쉬는_시간_뒤_내린다() {
    rt::run(async {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().to_str().unwrap().to_owned();
        let probe = bind(Address::loopback(0), handler(|_| async { Response::text(200, "") })).unwrap();
        let port = probe.port();
        probe.stop(true);
        let script = format!("{place}/launch-model");
        let own = std::env::current_exe().unwrap();
        fs::write(&script, format!("#!/bin/sh\nexec '{}' --ignored --exact 가짜_모델_서버\n", own.display())).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let servers = LocalModelServers::new(LocalModelServersInit { idle_ms: Some(100), poll_ms: Some(50), ready_ms: Some(20_000) });
        let endpoint = ModelEndpoint::new(Some(&format!("http://127.0.0.1:{port}")), None);
        assert!(!endpoint.reachable(None).await);
        let launched = Rc::new(Cell::new(0));
        let mut env: agent_core::Env = std::env::vars().collect();
        env.insert("FAKE_PORT".to_owned(), port.to_string());
        let launch = ModelLaunch { executable: script, cwd: place.clone(), env, log: format!("{place}/model.log") };
        let counted = launched.clone();
        let release = servers.acquire(&endpoint, Some(launch), &move || counted.set(counted.get() + 1)).await.unwrap();
        assert_eq!(launched.get(), 1);
        assert_eq!(endpoint.models().await.unwrap(), ["m"]);
        assert!(servers.started(&endpoint));
        let again = servers.acquire(&endpoint, None, &|| {}).await.unwrap();
        again();
        release();
        until_within(|| !servers.started(&endpoint), 5_000).await.unwrap();
        let mut down = false;
        for _ in 0..40 {
            down = !endpoint.reachable(Some(200)).await;
            if down {
                break;
            }
            rt::sleep(50).await;
        }
        assert!(down);
    });
}

#[test]
fn 서버가_꺼져_있고_실행_명령이_없으면_그_까닭으로_실패한다() {
    rt::run(async {
        let endpoint = ModelEndpoint::new(Some("http://127.0.0.1:9/v1"), None);
        let error = servers().acquire(&endpoint, None, &|| {}).await.err().unwrap();
        assert_eq!(agent_error_code(&error), Some(AgentErrorCode::LaunchFailed));
    });
}

#[test]
fn 두_세션이_한꺼번에_찾아도_서버는_하나만_띄운다() {
    rt::run(async {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().to_str().unwrap().to_owned();
        let probe = bind(Address::loopback(0), handler(|_| async { Response::text(200, "") })).unwrap();
        let port = probe.port();
        probe.stop(true);
        let script = format!("{place}/launch-model");
        let own = std::env::current_exe().unwrap();
        fs::write(&script, format!("#!/bin/sh\necho 시작 >> '{place}/runs'\nexec '{}' --ignored --exact 가짜_모델_서버\n", own.display())).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let servers = LocalModelServers::new(LocalModelServersInit { idle_ms: Some(100), poll_ms: Some(50), ready_ms: Some(20_000) });
        let endpoint = ModelEndpoint::new(Some(&format!("http://127.0.0.1:{port}")), None);
        let mut env: agent_core::Env = std::env::vars().collect();
        env.insert("FAKE_PORT".to_owned(), port.to_string());
        let launch = ModelLaunch { executable: script, cwd: place.clone(), env, log: format!("{place}/logs/model.log") };
        let launched = Cell::new(0);
        let count = || launched.set(launched.get() + 1);
        let (first, second) =
            futures::future::join(servers.acquire(&endpoint, Some(launch.clone()), &count), servers.acquire(&endpoint, Some(launch), &count)).await;
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(launched.get(), 1);
        assert_eq!(fs::read_to_string(format!("{place}/runs")).unwrap(), "시작\n");
        first();
        second();
        until_within(|| !servers.started(&endpoint), 5_000).await.unwrap();
    });
}

#[test]
fn 실행_기록을_둘_자리가_없으면_어느_자리인지_말한다() {
    rt::run(async {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().to_str().unwrap().to_owned();
        fs::write(format!("{place}/file"), "").unwrap();
        fs::create_dir(format!("{place}/taken")).unwrap();
        let endpoint = ModelEndpoint::new(Some("http://127.0.0.1:9/v1"), None);
        let try_log = async |log: String| {
            let launch = ModelLaunch { executable: "/usr/bin/true".to_owned(), cwd: place.clone(), env: Default::default(), log };
            servers().acquire(&endpoint, Some(launch), &|| {}).await.err().unwrap().to_string()
        };
        assert_eq!(try_log(format!("{place}/file/logs/model.log")).await, format!("ENOTDIR: not a directory, mkdir '{place}/file/logs'"));
        assert_eq!(try_log(format!("{place}/taken")).await, format!("EISDIR: illegal operation on a directory, open '{place}/taken'"));
    });
}

#[test]
fn 모델_목록을_못_읽으면_서버_정보를_기다리지_않고_연결이_실패한다() {
    rt::run(async {
        let rig = rig(Vec::new());
        let asked = Rc::new(Cell::new(0));
        let count = asked.clone();
        rig.fake.route("http://fake-llm.invalid/v1/models", move |_| {
            count.set(count.get() + 1);
            let first = count.get() == 1;
            async move { if first { Response::json(200, &json!({ "data": [] })) } else { Response::json(500, &json!({ "error": { "message": "터졌다" } })) } }
        });
        rig.fake.route("http://fake-llm.invalid/props", |_| std::future::pending());
        let live = rig.start(allow(), None);
        let error = rt::within(2_000, live.session.opened()).await.unwrap().unwrap_err();
        assert_eq!(error.to_string(), "터졌다");
        assert_eq!(asked.get(), 2);
    });
}
