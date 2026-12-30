use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_core::{Env, pump_text};
use agent_protocol::{JsonObject, ToolDiff, ToolKind, ToolLocation, jbool, jget, jint, jstr};
use jskit::child::heed_signals;
use jskit::regex::RegexExt;
use jskit::rt::{self, AbortSignal, LocalFuture};
use jskit::{Error, Result, re, text};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::glob::GlobScan;
use crate::paths::{absolute, failure_text, shown, which};

#[derive(Clone)]
pub struct ToolContext {
    pub cwd: String,
    pub env: Env,
    pub signal: AbortSignal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutcome {
    pub text: String,
    pub failed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolShape {
    pub kind: ToolKind,
    pub title: String,
    pub locations: Option<Vec<ToolLocation>>,
    pub diffs: Option<Vec<ToolDiff>>,
}

impl ToolShape {
    pub fn titled(kind: ToolKind, title: impl Into<String>) -> Self {
        ToolShape { kind, title: title.into(), locations: None, diffs: None }
    }
}

pub type ShapeTool = Rc<dyn Fn(&Value, &str) -> ToolShape>;
pub type RunTool = Rc<dyn Fn(Value, ToolContext) -> LocalFuture<Result<ToolOutcome>>>;

#[derive(Clone)]
pub struct BuiltinTool {
    pub name: String,
    pub description: String,
    pub parameters: JsonObject,
    pub kind: ToolKind,
    pub edits: bool,
    pub shape: ShapeTool,
    pub run: RunTool,
}

pub const OUTPUT_LIMIT: usize = 20_000;
const READ_LINES: i64 = 600;
const LINE_LIMIT: usize = 2_000;
const BASH_TIMEOUT_SECONDS: i64 = 120;
const BASH_TIMEOUT_MAX: i64 = 600;
const GREP_TIMEOUT_MS: u64 = 60_000;
const KILL_AFTER_MS: u64 = 2_000;
const GLOB_LIMIT: usize = 300;
const GREP_LIMIT: usize = 200;

pub fn clip(value: &str, limit: usize) -> String {
    let length = text::len(value);
    if length <= limit {
        return value.to_owned();
    }
    let head = limit * 2 / 5;
    let tail = limit - head;
    format!("{}\n\n… (가운데 {}자 생략) …\n\n{}", text::slice(value, 0, head as i64), length - limit, text::slice_from(value, -(tail as i64)))
}

pub(crate) fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(fields) => fields,
        _ => JsonObject::new(),
    }
}

pub(crate) fn fail(message: impl Into<String>) -> ToolOutcome {
    ToolOutcome { text: message.into(), failed: true }
}

pub(crate) fn done(message: impl Into<String>) -> ToolOutcome {
    ToolOutcome { text: message.into(), failed: false }
}

fn filled<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    jstr(jget(input, &[key])).filter(|value| !value.is_empty())
}

fn target(input: &Value, cwd: &str) -> Option<String> {
    filled(input, "file_path").map(|path| absolute(path, cwd))
}

fn wanted(input: &Value, cwd: &str) -> std::result::Result<String, ToolOutcome> {
    target(input, cwd).ok_or_else(|| fail("file_path 가 비어 있습니다."))
}

fn at_once(run: impl Fn(&Value, &str) -> Result<ToolOutcome, ToolStop> + 'static) -> RunTool {
    Rc::new(move |input, context| {
        rt::ready(match run(&input, &context.cwd) {
            Ok(outcome) | Err(ToolStop::Said(outcome)) => Ok(outcome),
            Err(ToolStop::Broke(error)) => Err(error),
        })
    })
}

enum ToolStop {
    Said(ToolOutcome),
    Broke(Error),
}

impl From<ToolOutcome> for ToolStop {
    fn from(outcome: ToolOutcome) -> Self {
        ToolStop::Said(outcome)
    }
}

fn broke(action: &'static str, path: &str) -> impl Fn(std::io::Error) -> ToolStop {
    move |error| ToolStop::Broke(Error::msg(failure_text(&error, action, path)))
}

fn read_text(path: &str) -> Result<String, ToolStop> {
    if Path::new(path).is_dir() {
        return Err(ToolStop::Broke(Error::msg("EISDIR: illegal operation on a directory, read")));
    }
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).map_err(broke("open", path))
}

fn file_title(name: &str, path: Option<&str>, cwd: &str) -> String {
    path.map_or_else(|| name.to_owned(), |path| format!("{name} {}", shown(path, cwd)))
}

fn read_tool() -> BuiltinTool {
    BuiltinTool {
        name: "Read".to_owned(),
        description: "텍스트 파일을 줄 번호와 함께 읽습니다. 긴 파일은 offset(1부터 세는 줄)과 limit 로 나눠 읽습니다.".to_owned(),
        parameters: object(json!({
            "type": "object",
            "properties": {
                "file_path": { "type": "string", "description": "읽을 파일의 경로" },
                "offset": { "type": "integer", "description": "읽기 시작할 줄(1부터)" },
                "limit": { "type": "integer", "description": "읽을 줄 수" },
            },
            "required": ["file_path"],
        })),
        kind: ToolKind::Read,
        edits: false,
        shape: Rc::new(|input, cwd| {
            let path = target(input, cwd);
            ToolShape {
                kind: ToolKind::Read,
                title: file_title("Read", path.as_deref(), cwd),
                locations: path.map(|path| vec![ToolLocation { path, line: Some(first_line(input)) }]),
                diffs: None,
            }
        }),
        run: at_once(|input, cwd| {
            let path = wanted(input, cwd)?;
            if !Path::new(&path).exists() {
                return Ok(fail(format!("파일이 없습니다: {path}")));
            }
            if Path::new(&path).is_dir() {
                return Ok(fail(format!("디렉터리입니다: {path}. 목록은 Glob 이나 Bash 의 ls 로 봅니다.")));
            }
            let bytes = fs::read(&path).map_err(broke("open", &path))?;
            if bytes.iter().take(8_000).any(|byte| *byte == 0) {
                return Ok(fail(format!("이진 파일이라 읽지 않습니다: {path}")));
            }
            Ok(done(numbered(&String::from_utf8_lossy(&bytes), first_line(input), jint(jget(input, &["limit"])).unwrap_or(READ_LINES).max(1))))
        }),
    }
}

fn first_line(input: &Value) -> i64 {
    jint(jget(input, &["offset"])).unwrap_or(1).max(1)
}

fn numbered(source: &str, offset: i64, limit: i64) -> String {
    if source.is_empty() {
        return "(빈 파일)".to_owned();
    }
    let mut body = String::new();
    let mut length = 0;
    let mut last = offset - 1;
    let from = usize::try_from(offset - 1).unwrap_or(usize::MAX);
    for (line, number) in source.split('\n').skip(from).zip(offset..offset.saturating_add(limit)) {
        let row =
            if text::len(line) > LINE_LIMIT { format!("{number}\t{}…\n", text::slice(line, 0, LINE_LIMIT as i64)) } else { format!("{number}\t{line}\n") };
        length += text::len(&row);
        if length > OUTPUT_LIMIT {
            break;
        }
        body.push_str(&row);
        last = number;
    }
    let more = line_count(source) - last;
    if more > 0 { format!("{body}… ({more}줄 더 있습니다. offset {} 부터 이어 읽습니다)", last + 1) } else { body }
}

fn line_count(source: &str) -> i64 {
    source.matches('\n').count() as i64 + 1
}

fn write_tool() -> BuiltinTool {
    BuiltinTool {
        name: "Write".to_owned(),
        description: "파일 전체를 새 내용으로 씁니다. 없는 파일과 폴더는 만듭니다. 있는 파일의 일부만 바꿀 때는 Edit 를 씁니다.".to_owned(),
        parameters: object(json!({
            "type": "object",
            "properties": {
                "file_path": { "type": "string", "description": "쓸 파일의 경로" },
                "content": { "type": "string", "description": "파일의 전체 내용" },
            },
            "required": ["file_path", "content"],
        })),
        kind: ToolKind::Edit,
        edits: true,
        shape: Rc::new(|input, cwd| {
            let path = target(input, cwd);
            let old_text = path.as_deref().filter(|path| Path::new(path).is_file()).and_then(|path| read_text(path).ok());
            edit_shape("Write", path, old_text, jstr(jget(input, &["content"])), cwd)
        }),
        run: at_once(|input, cwd| {
            let path = wanted(input, cwd)?;
            let content = jstr(jget(input, &["content"])).ok_or_else(|| fail("content 가 없습니다."))?;
            if Path::new(&path).is_dir() {
                return Ok(fail(format!("디렉터리입니다: {path}")));
            }
            if let Some(directory) = Path::new(&path).parent() {
                fs::create_dir_all(directory).map_err(broke("mkdir", &directory.to_string_lossy()))?;
            }
            fs::write(&path, content).map_err(broke("open", &path))?;
            Ok(done(format!("썼습니다: {path} ({}줄)", line_count(content))))
        }),
    }
}

fn edit_shape(name: &str, path: Option<String>, old_text: Option<String>, new_text: Option<&str>, cwd: &str) -> ToolShape {
    ToolShape {
        kind: ToolKind::Edit,
        title: file_title(name, path.as_deref(), cwd),
        locations: path.clone().map(|path| vec![ToolLocation { path, line: None }]),
        diffs: path.zip(new_text).map(|(path, new_text)| vec![ToolDiff { path, old_text, new_text: new_text.to_owned() }]),
    }
}

fn edit_tool() -> BuiltinTool {
    BuiltinTool {
        name: "Edit".to_owned(),
        description: "파일에서 old_string 을 new_string 으로 바꿉니다. old_string 은 파일의 글과 공백까지 똑같아야 하고 한 번만 나와야 합니다(여러 곳을 모두 바꿀 때는 replace_all).".to_owned(),
        parameters: object(json!({
            "type": "object",
            "properties": {
                "file_path": { "type": "string", "description": "고칠 파일의 경로" },
                "old_string": { "type": "string", "description": "바꿀 원래 글" },
                "new_string": { "type": "string", "description": "새 글" },
                "replace_all": { "type": "boolean", "description": "나오는 곳을 모두 바꿀지" },
            },
            "required": ["file_path", "old_string", "new_string"],
        })),
        kind: ToolKind::Edit,
        edits: true,
        shape: Rc::new(|input, cwd| {
            let old_text = filled(input, "old_string").map(str::to_owned);
            edit_shape("Edit", target(input, cwd), old_text, jstr(jget(input, &["new_string"])), cwd)
        }),
        run: at_once(|input, cwd| {
            let path = wanted(input, cwd)?;
            let (Some(old_text), Some(new_text)) = (jstr(jget(input, &["old_string"])), jstr(jget(input, &["new_string"]))) else {
                return Ok(fail("old_string 과 new_string 이 모두 있어야 합니다."));
            };
            if old_text == new_text {
                return Ok(fail("old_string 과 new_string 이 같습니다."));
            }
            if !Path::new(&path).exists() {
                return Ok(fail(format!("파일이 없습니다: {path}. 새 파일은 Write 로 만듭니다.")));
            }
            let source = read_text(&path)?;
            if old_text.is_empty() {
                return Ok(fail("old_string 이 비어 있습니다. 새 파일은 Write 로 만듭니다."));
            }
            let count = source.matches(old_text).count();
            if count == 0 {
                return Ok(fail("old_string 을 파일에서 찾지 못했습니다. Read 로 지금 내용을 다시 읽고 공백까지 똑같이 옮깁니다."));
            }
            if count > 1 && jbool(jget(input, &["replace_all"])) != Some(true) {
                return Ok(fail(format!("old_string 이 {count}곳에 있습니다. 앞뒤 줄을 더 넣어 한 곳만 가리키거나 replace_all 을 켭니다.")));
            }
            fs::write(&path, source.replace(old_text, new_text)).map_err(broke("open", &path))?;
            Ok(done(format!("고쳤습니다: {path} ({count}곳)")))
        }),
    }
}

struct Spawned {
    output: String,
    code: Option<i32>,
    timed_out: bool,
    cancelled: bool,
}

impl Spawned {
    fn code_text(&self) -> String {
        self.code.map_or_else(|| "?".to_owned(), |code| code.to_string())
    }
}

async fn run_process(argv: &[String], context: &ToolContext, timeout_ms: u64) -> Spawned {
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).current_dir(&context.cwd).env_clear().envs(&context.env);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let mut child = match heed_signals(&mut command).spawn() {
        Ok(child) => child,
        Err(error) => {
            let output = failure_text(&error, "posix_spawn", &argv[0]);
            return Spawned { output, code: Some(-1), timed_out: false, cancelled: context.signal.aborted() };
        }
    };
    let group = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok());
    let code = Rc::new(Cell::new(None));
    let seen = code.clone();
    let stop = move || {
        let Some(group) = group else { return };
        unsafe { libc::kill(-group, libc::SIGTERM) };
        let seen = seen.clone();
        rt::set_timeout(KILL_AFTER_MS, move || {
            if seen.get().is_none() {
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
        });
    };
    let (timed_out, cancelled) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
    let timer = rt::set_timeout(timeout_ms, {
        let (stop, timed_out) = (stop.clone(), timed_out.clone());
        move || {
            timed_out.set(true);
            stop();
        }
    });
    let unsubscribe = context.signal.on_abort({
        let cancelled = cancelled.clone();
        move || {
            cancelled.set(true);
            stop();
        }
    });
    let output = RefCell::new(String::new());
    let length = Cell::new(0);
    let take = |chunk: &str| {
        if length.get() < OUTPUT_LIMIT * 4 {
            length.set(length.get() + text::len(chunk));
            output.borrow_mut().push_str(chunk);
        }
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    futures::join!(
        async {
            if let Some(stdout) = stdout {
                pump_text(stdout, take).await;
            }
        },
        async {
            if let Some(stderr) = stderr {
                pump_text(stderr, take).await;
            }
        },
        async {
            code.set(child.wait().await.ok().and_then(|status| status.code()));
        },
    );
    timer.clear();
    unsubscribe();
    Spawned { output: output.into_inner(), code: code.get(), timed_out: timed_out.get(), cancelled: cancelled.get() }
}

fn shell_of(env: &Env) -> String {
    env.get("SHELL").filter(|shell| !shell.is_empty() && Path::new(shell).exists()).cloned().unwrap_or_else(|| "/bin/bash".to_owned())
}

fn bash_tool() -> BuiltinTool {
    BuiltinTool {
        name: "Bash".to_owned(),
        description: format!(
            "셸 명령을 작업 폴더에서 실행하고 표준 출력과 오류를 돌려줍니다. 명령마다 새 셸이라 cd 는 다음 명령에 남지 않습니다. 기본 제한 시간은 {BASH_TIMEOUT_SECONDS}초입니다."
        ),
        parameters: object(json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "실행할 명령" },
                "timeout": { "type": "integer", "description": format!("제한 시간(초, 최대 {BASH_TIMEOUT_MAX})") },
            },
            "required": ["command"],
        })),
        kind: ToolKind::Execute,
        edits: false,
        shape: Rc::new(|input, _| ToolShape::titled(ToolKind::Execute, filled(input, "command").unwrap_or("Terminal"))),
        run: Rc::new(|input, context| {
            rt::boxed(async move {
                let Some(command) = filled(&input, "command") else { return Ok(fail("command 가 비어 있습니다.")) };
                let seconds = jint(jget(&input, &["timeout"])).unwrap_or(BASH_TIMEOUT_SECONDS).clamp(1, BASH_TIMEOUT_MAX);
                let argv = [shell_of(&context.env), "-c".to_owned(), command.to_owned()];
                let result = run_process(&argv, &context, seconds as u64 * 1000).await;
                let body = clip(text::trim_end(&result.output), OUTPUT_LIMIT);
                let stopped = |note: String| Ok(fail(text::trim(&format!("{body}\n({note})"))));
                if result.cancelled {
                    return stopped("사용자가 멈췄습니다".to_owned());
                }
                if result.timed_out {
                    return stopped(format!("{seconds}초 제한 시간을 넘겨 멈췄습니다"));
                }
                if result.code != Some(0) {
                    return stopped(format!("종료 코드 {}", result.code_text()));
                }
                Ok(done(if body.is_empty() { "(출력 없음)".to_owned() } else { body }))
            })
        }),
    }
}

fn search_root(input: &Value, cwd: &str) -> String {
    filled(input, "path").map_or_else(|| cwd.to_owned(), |path| absolute(path, cwd))
}

struct GrepQuery<'a> {
    pattern: &'a str,
    root: &'a str,
    glob: Option<&'a str>,
    content: bool,
    ignore_case: bool,
}

fn grep_command(rg: Option<&str>, query: &GrepQuery<'_>) -> Vec<String> {
    let mode = if query.content { "-n" } else { "-l" };
    let case = query.ignore_case.then_some("-i");
    let mut argv: Vec<String> = match rg {
        Some(rg) => [rg, mode, "--no-heading", "--color=never", "--max-columns=500"].into_iter().chain(case).map(str::to_owned).collect(),
        None => ["grep", "-rE", mode].into_iter().chain(case).map(str::to_owned).collect(),
    };
    match (rg, query.glob) {
        (Some(_), Some(glob)) => argv.extend(["--glob".to_owned(), glob.to_owned()]),
        (None, Some(glob)) => argv.push(format!("--include={glob}")),
        (_, None) => {}
    }
    if rg.is_none() {
        argv.extend(["--exclude-dir=node_modules".to_owned(), "--exclude-dir=.git".to_owned()]);
    }
    argv.extend(["-e", query.pattern, query.root].map(str::to_owned));
    argv
}

fn grep_tool() -> BuiltinTool {
    BuiltinTool {
        name: "Grep".to_owned(),
        description: "정규식으로 파일 내용을 찾습니다(ripgrep). 기본은 찾은 파일 목록이고, output_mode 를 content 로 하면 줄 번호와 함께 그 줄을 보여줍니다."
            .to_owned(),
        parameters: object(json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "찾을 정규식" },
                "path": { "type": "string", "description": "찾을 파일이나 폴더(기본은 작업 폴더)" },
                "glob": { "type": "string", "description": "파일 이름 거르개, 예: *.ts" },
                "ignore_case": { "type": "boolean", "description": "대소문자를 가리지 않을지" },
                "output_mode": { "type": "string", "enum": ["files_with_matches", "content"], "description": "결과 모양" },
            },
            "required": ["pattern"],
        })),
        kind: ToolKind::Search,
        edits: false,
        shape: Rc::new(|input, cwd| {
            let place = filled(input, "path").map_or_else(String::new, |path| format!(" {}", shown(&absolute(path, cwd), cwd)));
            ToolShape::titled(ToolKind::Search, format!("grep \"{}\"{place}", filled(input, "pattern").unwrap_or_default()))
        }),
        run: Rc::new(|input, context| {
            rt::boxed(async move {
                let Some(pattern) = filled(&input, "pattern") else { return Ok(fail("pattern 이 비어 있습니다.")) };
                let search = context.env.get("PATH").cloned().unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
                let query = GrepQuery {
                    pattern,
                    root: &search_root(&input, &context.cwd),
                    glob: filled(&input, "glob"),
                    content: filled(&input, "output_mode") == Some("content"),
                    ignore_case: jbool(jget(&input, &["ignore_case"])) == Some(true),
                };
                let result = run_process(&grep_command(which("rg", &search).as_deref(), &query), &context, GREP_TIMEOUT_MS).await;
                let output = text::trim(&result.output);
                if result.code == Some(1) && output.is_empty() {
                    return Ok(done("찾은 것이 없습니다."));
                }
                if result.code != Some(0) {
                    return Ok(fail(if output.is_empty() {
                        format!("grep 이 실패했습니다(종료 코드 {})", result.code_text())
                    } else {
                        clip(output, OUTPUT_LIMIT)
                    }));
                }
                let inside = format!("{}/", context.cwd);
                let lines: Vec<&str> = text::trim_end(&result.output).split('\n').map(|line| line.strip_prefix(&inside).unwrap_or(line)).collect();
                let mut listing = lines[..lines.len().min(GREP_LIMIT)].join("\n");
                if lines.len() > GREP_LIMIT {
                    listing.push_str(&format!("\n… ({}줄 더 있습니다. 범위를 좁힙니다)", lines.len() - GREP_LIMIT));
                }
                Ok(done(clip(&listing, OUTPUT_LIMIT)))
            })
        }),
    }
}

fn skipped(path: &str) -> bool {
    re!(r"(^|/)(node_modules|\.git|dist|build|\.next|\.venv|__pycache__)/").test(path)
}

struct Found {
    paths: Vec<String>,
    more: bool,
}

fn scan(root: &str, pattern: &str, stopped: &AtomicBool) -> Found {
    let mut found = Found { paths: Vec::new(), more: false };
    for path in GlobScan::new(Path::new(root), pattern, |directory| skipped(directory) || stopped.load(Ordering::Relaxed)) {
        if skipped(&path) {
            continue;
        }
        if found.paths.len() >= GLOB_LIMIT {
            found.more = true;
            break;
        }
        found.paths.push(path);
    }
    found.paths.sort_by(|left, right| text::compare(left, right));
    found
}

fn glob_tool() -> BuiltinTool {
    BuiltinTool {
        name: "Glob".to_owned(),
        description: "glob 패턴으로 파일 경로를 찾습니다. 예: **/*.ts, src/**/test*.py".to_owned(),
        parameters: object(json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "glob 패턴" },
                "path": { "type": "string", "description": "찾기 시작할 폴더(기본은 작업 폴더)" },
            },
            "required": ["pattern"],
        })),
        kind: ToolKind::Search,
        edits: false,
        shape: Rc::new(|input, cwd| {
            let place = filled(input, "path").map_or_else(String::new, |path| format!(" {}", shown(&absolute(path, cwd), cwd)));
            ToolShape::titled(ToolKind::Search, format!("Find{place} {}", filled(input, "pattern").unwrap_or_default()))
        }),
        run: Rc::new(|input, context| {
            rt::boxed(async move {
                let Some(pattern) = filled(&input, "pattern").map(str::to_owned) else { return Ok(fail("pattern 이 비어 있습니다.")) };
                let root = search_root(&input, &context.cwd);
                if !Path::new(&root).exists() {
                    return Ok(fail(format!("폴더가 없습니다: {root}")));
                }
                if !pattern.starts_with('/') {
                    fs::read_dir(&root).map_err(|error| Error::msg(failure_text(&error, "open", &root)))?;
                }
                let stopped = Arc::new(AtomicBool::new(false));
                let unsubscribe = context.signal.on_abort({
                    let stopped = stopped.clone();
                    move || stopped.store(true, Ordering::Relaxed)
                });
                let place = root.clone();
                let scanned = context.signal.race(rt::blocking(move || scan(&place, &pattern, &stopped))).await;
                unsubscribe();
                let Ok(found) = scanned else { return Ok(fail("사용자가 멈췄습니다.")) };
                let Found { paths, more } = found?;
                if paths.is_empty() {
                    return Ok(done("찾은 파일이 없습니다."));
                }
                let prefix = if root == context.cwd { String::new() } else { format!("{}/", shown(&root, &context.cwd)) };
                let mut listing = paths.iter().map(|path| format!("{prefix}{path}")).collect::<Vec<_>>().join("\n");
                if more {
                    listing.push_str(&format!("\n… ({GLOB_LIMIT}개까지만 보입니다. 패턴을 좁힙니다)"));
                }
                Ok(done(listing))
            })
        }),
    }
}

pub fn builtin_tools() -> Vec<BuiltinTool> {
    vec![read_tool(), write_tool(), edit_tool(), bash_tool(), grep_tool(), glob_tool()]
}

pub fn builtin_tool(name: &str) -> Option<BuiltinTool> {
    builtin_tools().into_iter().find(|tool| tool.name == name)
}
