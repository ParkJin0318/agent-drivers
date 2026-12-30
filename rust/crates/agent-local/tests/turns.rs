mod support;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use agent_core::{AgentConnection, AgentConnectionEvents, AgentMcpServer, AgentSessionSpec, McpHeader, PromptFile, PromptInput, SessionOpen, agent_error_code};
use agent_local::{LocalConnection, LocalConnectionInit, LocalModelServers, LocalModelServersInit, LocalSessionFiles, ModelEndpoint};
use agent_protocol::{AgentKind, ElicitationRequest, ImageAttachment, PermissionDecision, PermissionRequest, SessionUpdate};
use httpkit::Response;
use jskit::regex::Captures;
use jskit::rt::{self, AbortSignal, LocalFuture, boxed, ready};
use jskit::{Result, re};
use serde_json::{Value, json};
use support::fake_openai::FakeOpenAI;
use support::{golden, plant, strings};

struct Recorder {
    events: RefCell<Vec<Value>>,
    decisions: RefCell<VecDeque<PermissionDecision>>,
}

impl AgentConnectionEvents for Recorder {
    fn update(&self, update: SessionUpdate) {
        self.events.borrow_mut().push(json!(update));
    }

    fn permission(&self, request: PermissionRequest, _withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>> {
        self.events.borrow_mut().push(json!({ "permission": request }));
        ready(Ok(self.decisions.borrow_mut().pop_front().unwrap_or(PermissionDecision::Cancelled)))
    }

    fn elicitation(&self, _request: ElicitationRequest, _withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        ready(Ok(json!({})))
    }

    fn exited(&self, code: i32, _stderr_tail: String) {
        self.events.borrow_mut().push(json!({ "exited": code }));
    }
}

fn mcp_server(fake: &FakeOpenAI, mcp: &Value, seen: Rc<RefCell<Vec<Value>>>) {
    let mcp = mcp.clone();
    fake.route("http://mcp.invalid", move |request| {
        let (mcp, seen) = (mcp.clone(), seen.clone());
        async move {
            let raw = request.text().await.unwrap();
            let body: Value = serde_json::from_str(&raw).unwrap();
            let mut headers = json!({});
            for name in ["accept", "content-type", "authorization", "mcp-session-id", "mcp-protocol-version"] {
                if let Some(value) = request.header(name) {
                    headers[name] = json!(value);
                }
            }
            seen.borrow_mut().push(json!({ "url": request.url.as_str(), "method": request.method.as_str(), "headers": headers, "body": raw }));
            let Some(id) = body.get("id") else { return Response::empty(202) };
            let result = match body["method"].as_str() {
                Some("initialize") => {
                    json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} }, "serverInfo": { "name": "demo", "version": "1" } })
                }
                Some("tools/list") => json!({ "tools": mcp["tools"] }),
                _ => mcp["results"][body["params"]["name"].as_str().unwrap()].clone(),
            };
            let answer = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            let sse = mcp["sse"] == true;
            let (kind, body) = if sse { ("text/event-stream", format!("event: message\ndata: {answer}\n\n")) } else { ("application/json", answer) };
            Response::text(200, body).with("content-type", kind).with("mcp-session-id", "session-1")
        }
    });
}

fn files_under(root: &Path, folder: &Path, found: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(root, &path, found);
        } else {
            found.push((path.strip_prefix(root).unwrap().to_str().unwrap().to_owned(), fs::read_to_string(&path).unwrap()));
        }
    }
}

fn hide_ids(text: &str) -> String {
    let mut ids: Vec<String> = Vec::new();
    re!("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .replace_all(text, |found: &Captures<'_>| {
            let id = found[0].to_owned();
            let at = ids.iter().position(|known| *known == id).unwrap_or_else(|| {
                ids.push(id);
                ids.len() - 1
            });
            format!("#{}", at + 1)
        })
        .into_owned()
}

fn hide_times(text: &str) -> String {
    re!(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}Z").replace_all(text, "NOW").into_owned()
}

fn spec_of(scenario: &Value, root: &str, cwd: &str) -> AgentSessionSpec {
    let wanted = scenario.get("spec").cloned().unwrap_or(json!({}));
    let mut spec = AgentSessionSpec::new(AgentKind::Local, cwd, "");
    spec.env = [("HOME".to_owned(), root.to_owned()), ("PATH".to_owned(), "/usr/bin:/bin".to_owned())].into_iter().collect();
    spec.system_prompt_append = wanted["systemPromptAppend"].as_str().map(str::to_owned);
    spec.additional_directories = strings(&wanted["additionalDirectories"]);
    spec.denied_tools = wanted["deniedTools"].is_array().then(|| strings(&wanted["deniedTools"]));
    spec.skip_permissions = wanted["skipPermissions"] == true;
    spec.thinking_off = wanted["thinkingOff"] == true;
    if scenario.get("mcp").is_some() {
        let header = McpHeader { name: "Authorization".to_owned(), value: "Bearer x".to_owned() };
        spec.mcp_servers = vec![AgentMcpServer { name: "demo".to_owned(), url: "http://mcp.invalid/demo".to_owned(), headers: vec![header] }];
    }
    spec
}

fn prompt_of(step: &Value) -> PromptInput {
    let files = step["files"].as_array().into_iter().flatten();
    PromptInput {
        files: files.map(|file| PromptFile { path: file["path"].as_str().unwrap().to_owned(), directory: file["directory"] == true }).collect(),
        images: vec![
            ImageAttachment { id: "image".to_owned(), media_type: "image/png".to_owned(), data: vec![0; 3] };
            step["images"].as_u64().unwrap_or(0) as usize
        ],
        ..PromptInput::text(step["text"].as_str().unwrap())
    }
}

struct Play {
    root: String,
    fake: Rc<FakeOpenAI>,
    files: Rc<LocalSessionFiles>,
    spec: AgentSessionSpec,
    recorder: Rc<Recorder>,
}

impl Play {
    fn connect(&self, open: SessionOpen) -> Rc<LocalConnection> {
        let connection = LocalConnection::new(LocalConnectionInit {
            spec: self.spec.clone(),
            open,
            endpoint: ModelEndpoint::new(Some(&self.fake.base), Some(self.fake.fetcher())),
            servers: LocalModelServers::new(LocalModelServersInit::default()),
            files: self.files.clone(),
            launch: None,
            models_cache: Some(format!("{}/local-models.json", self.root)),
            fetcher: Some(self.fake.fetcher()),
            now: Some(Rc::new(|| 1_767_323_045_678)),
        });
        connection.start(self.recorder.clone()).unwrap();
        connection
    }

    async fn take(&self, connection: &mut Rc<LocalConnection>, session_id: &mut String, step: &Value) -> Result<Value> {
        let word = |name: &str| step[name].as_str().unwrap().to_owned();
        match step["op"].as_str().unwrap() {
            "config" => return Ok(json!(connection.set_config(&word("id"), &word("value")).await?)),
            "options" => return Ok(json!(connection.options().await?)),
            "rename" => return Ok(json!(connection.rename(&word("title")).unwrap().await?)),
            "prompt" => return Ok(json!(connection.prompt(prompt_of(step)).await?)),
            "reopen" => {
                connection.close_input();
                *connection = self.connect(SessionOpen::Resume { session_id: session_id.clone(), replay: step["replay"] == true });
            }
            _ => {}
        }
        let opened = connection.open().await?;
        *session_id = opened.session_id.clone();
        Ok(json!(opened))
    }
}

async fn play(scenario: &Value) -> Value {
    let kept = tempfile::Builder::new().prefix("local-golden-").tempdir().unwrap();
    let root = kept.path().to_str().unwrap().to_owned();
    let cwd = format!("{root}/repo");
    fs::create_dir(&cwd).unwrap();
    plant(Path::new(&cwd), scenario.get("files").unwrap_or(&Value::Null));
    let fake = FakeOpenAI::new();
    fake.script(serde_json::from_value(scenario["turns"].clone()).unwrap());
    if let Some(size) = scenario["contextSize"].as_i64() {
        fake.context_size.set(size);
    }
    if scenario["models"].is_array() {
        *fake.models.borrow_mut() = strings(&scenario["models"]);
    }
    let mcp_requests: Rc<RefCell<Vec<Value>>> = Rc::default();
    if let Some(mcp) = scenario.get("mcp") {
        mcp_server(&fake, mcp, mcp_requests.clone());
    }
    let decisions = scenario.get("decisions").map(|decisions| serde_json::from_value(decisions.clone()).unwrap()).unwrap_or_default();
    let play = Play {
        spec: spec_of(scenario, &root, &cwd),
        files: LocalSessionFiles::new(format!("{root}/local-sessions")),
        recorder: Rc::new(Recorder { events: RefCell::default(), decisions: RefCell::new(decisions) }),
        fake,
        root,
    };
    let (mut connection, mut session_id, mut results) = (play.connect(SessionOpen::New), String::new(), Vec::new());
    for step in scenario["steps"].as_array().unwrap() {
        play.recorder.events.borrow_mut().push(json!({ "step": step["op"] }));
        results.push(match play.take(&mut connection, &mut session_id, step).await {
            Ok(value) => json!({ "ok": value }),
            Err(error) => json!({ "error": error.message(), "code": agent_error_code(&error) }),
        });
    }
    connection.close_input();

    let mut pool: Vec<String> = Vec::new();
    let mut put = |value: &Value| {
        let text = value.to_string();
        pool.iter().position(|known| *known == text).unwrap_or_else(|| {
            pool.push(text);
            pool.len() - 1
        })
    };
    let mut requests = Vec::new();
    for request in play.fake.requests.borrow().iter() {
        let mut request = request.clone();
        let messages: Vec<usize> = request["messages"].as_array().unwrap().iter().map(&mut put).collect();
        request["messages"] = json!(messages);
        if let Some(tools) = request.get_mut("tools") {
            *tools = json!(put(tools));
        }
        requests.push(request.to_string());
    }
    let mut written = Vec::new();
    files_under(kept.path(), kept.path(), &mut written);
    written.sort_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    let written: Vec<Value> = written.into_iter().map(|(name, text)| json!({ "name": name, "text": text })).collect();
    let events = play.recorder.events.borrow().clone();
    let got = json!({ "results": results, "events": events, "pool": pool, "requests": requests, "mcpRequests": *mcp_requests.borrow(), "written": written });
    let platform = if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS };
    serde_json::from_str(&hide_ids(&hide_times(&got.to_string().replace(&play.root, "ROOT").replace(platform, "PLATFORM")))).unwrap()
}

fn parsed_lines(text: &str) -> Vec<Value> {
    text.lines().map(|line| serde_json::from_str(line).unwrap_or_else(|_| json!(line))).collect()
}

fn differ(name: &str, got: &[Value], wanted: &[Value], wrong: &mut Vec<String>) {
    for index in 0..got.len().max(wanted.len()) {
        if got.get(index) != wanted.get(index) {
            let show = |value: Option<&Value>| value.map_or("(없음)".to_owned(), |value| value.to_string().chars().take(900).collect());
            wrong.push(format!("[{name} {index}]\n  받음 {}\n  바람 {}", show(got.get(index)), show(wanted.get(index))));
            return;
        }
    }
}

fn check(name: &str) {
    let wanted = golden(name);
    let got = rt::run(boxed({
        let scenario = wanted["scenario"].clone();
        async move { play(&scenario).await }
    }));
    let mut wrong = Vec::new();
    for part in ["results", "events", "pool", "requests", "mcpRequests"] {
        differ(part, got[part].as_array().unwrap(), wanted[part].as_array().unwrap(), &mut wrong);
    }
    let names = |value: &Value| value["written"].as_array().unwrap().iter().map(|file| file["name"].clone()).collect::<Vec<_>>();
    differ("written", &names(&got), &names(&wanted), &mut wrong);
    for (got, wanted) in got["written"].as_array().unwrap().iter().zip(wanted["written"].as_array().unwrap()) {
        differ(got["name"].as_str().unwrap(), &parsed_lines(got["text"].as_str().unwrap()), &parsed_lines(wanted["text"].as_str().unwrap()), &mut wrong);
    }
    assert!(wrong.is_empty(), "{name}\n{}", wrong.join("\n"));
}

#[test]
fn 글과_설정() {
    check("turn-talk");
}

#[test]
fn 열기_전에_바꾼_이름() {
    check("turn-early");
}

#[test]
fn 모델이_없는_서버() {
    check("turn-no-models");
}

#[test]
fn 도구() {
    check("turn-tools-turn");
}

#[test]
fn 모드() {
    check("turn-modes");
}

#[test]
fn 넘침() {
    check("turn-overflow");
}

#[test]
fn 줄이기() {
    check("turn-compact");
}

#[test]
fn mcp() {
    check("turn-mcp");
}

#[test]
fn 미룬_mcp() {
    check("turn-deferred");
}
