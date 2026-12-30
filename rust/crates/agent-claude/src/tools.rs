use std::cell::RefCell;
use std::collections::HashMap;

use agent_core::paths::relative;
use agent_protocol::{PlanEntry, PlanStatus, SubagentLaunch, ToolDiff, ToolImage, ToolKind, ToolLocation, jarr, jget, jint, jobj, jstr, jstring};
use indexmap::IndexMap;
use jskit::regex::RegexExt;
use jskit::text::trim;
use jskit::{num, re};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::human_turn::block_type;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolFacts {
    pub kind: ToolKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolLocation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diffs: Option<Vec<ToolDiff>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentLaunch>,
}

impl ToolFacts {
    fn new(kind: ToolKind, title: impl Into<String>) -> Self {
        ToolFacts { kind, title: title.into(), locations: None, diffs: None, subagent: None }
    }

    fn at(mut self, path: Option<&str>) -> Self {
        self.locations = path.map(|path| vec![ToolLocation { path: path.to_owned(), line: None }]);
        self
    }
}

pub const PLAN_TOOLS: [&str; 5] = ["TodoWrite", "TaskCreate", "TaskUpdate", "TaskList", "TaskGet"];

thread_local! {
    static REAL_PATHS: RefCell<HashMap<String, String>> = RefCell::default();
}

fn real_cwd(cwd: &str) -> String {
    REAL_PATHS.with_borrow_mut(|paths| {
        paths
            .entry(cwd.to_owned())
            .or_insert_with(|| std::fs::canonicalize(cwd).map_or_else(|_| cwd.to_owned(), |real| real.to_string_lossy().into_owned()))
            .clone()
    })
}

fn display_path(path: &str, cwd: &str) -> String {
    if !path.starts_with('/') || cwd.is_empty() {
        return path.to_owned();
    }
    let inside = |base: &str| Some(relative(base, path)).filter(|inside| !inside.is_empty() && !inside.starts_with(".."));
    inside(cwd).or_else(|| inside(&real_cwd(cwd))).unwrap_or_else(|| path.to_owned())
}

fn text<'a>(input: Option<&'a Value>, key: &str) -> Option<&'a str> {
    jstr(jget(input, &[key])).filter(|value| !value.is_empty())
}

fn subagent_launch(input: Option<&Value>) -> SubagentLaunch {
    let prompt = text(input, "prompt");
    let task = text(input, "description").or_else(|| prompt.and_then(|prompt| trim(prompt).split('\n').next()));
    SubagentLaunch {
        kind: text(input, "subagent_type").map(str::to_owned),
        task: task.filter(|task| !task.is_empty()).map(str::to_owned),
        prompt: prompt.map(str::to_owned),
        model: text(input, "model").map(str::to_owned),
    }
}

fn is_true(input: Option<&Value>, key: &str) -> bool {
    jget(input, &[key]) == Some(&Value::Bool(true))
}

fn grep_title(input: Option<&Value>) -> String {
    let mut label = "grep".to_owned();
    for flag in ["-i", "-n"] {
        if is_true(input, flag) {
            label += &format!(" {flag}");
        }
    }
    for flag in ["-A", "-B", "-C"] {
        if let Some(value) = jint(jget(input, &[flag])) {
            label += &format!(" {flag} {value}");
        }
    }
    match text(input, "output_mode") {
        Some("files_with_matches") => label += " -l",
        Some("count") => label += " -c",
        _ => {}
    }
    if let Some(head) = jint(jget(input, &["head_limit"])) {
        label += &format!(" | head -{head}");
    }
    if let Some(glob) = text(input, "glob") {
        label += &format!(" --include=\"{glob}\"");
    }
    if let Some(kind) = text(input, "type") {
        label += &format!(" --type={kind}");
    }
    if let Some(pattern) = text(input, "pattern") {
        label += &format!(" \"{pattern}\"");
    }
    if let Some(path) = text(input, "path") {
        label += &format!(" {path}");
    }
    label
}

pub fn tool_facts(name: &str, input: Option<&Value>, cwd: &str) -> ToolFacts {
    let shown = |path: Option<&str>, bare: &str, verb: &str| path.map_or_else(|| bare.to_owned(), |path| format!("{verb} {}", display_path(path, cwd)));
    match name {
        "Read" => {
            let path = text(input, "file_path");
            let offset = jint(jget(input, &["offset"]));
            let start = offset.unwrap_or(1);
            let range = match (jint(jget(input, &["limit"])).filter(|limit| *limit > 0), offset) {
                (Some(limit), _) => format!(" ({start} - {})", num::to_string(start as f64 + limit as f64 - 1.0)),
                (None, Some(offset)) => format!(" (from line {offset})"),
                (None, None) => String::new(),
            };
            let mut facts = ToolFacts::new(ToolKind::Read, shown(path, "Read File", "Read") + &range);
            facts.locations = path.map(|path| vec![ToolLocation { path: path.to_owned(), line: Some(start.max(1)) }]);
            facts
        }
        "Write" => {
            let path = text(input, "file_path");
            let mut facts = ToolFacts::new(ToolKind::Edit, shown(path, "Write", "Write")).at(path);
            if let (Some(path), Some(content)) = (path, jstring(jget(input, &["content"]))) {
                facts.diffs = Some(vec![ToolDiff { path: path.to_owned(), old_text: None, new_text: content }]);
            }
            facts
        }
        "Edit" => {
            let path = text(input, "file_path");
            let old_text = jstring(jget(input, &["old_string"]));
            let new_text = jstring(jget(input, &["new_string"]));
            let mut facts = ToolFacts::new(ToolKind::Edit, shown(path, "Edit", "Edit")).at(path);
            if let Some(path) = path.filter(|_| old_text.is_some() || new_text.is_some()) {
                facts.diffs =
                    Some(vec![ToolDiff { path: path.to_owned(), old_text: old_text.filter(|text| !text.is_empty()), new_text: new_text.unwrap_or_default() }]);
            }
            facts
        }
        "NotebookEdit" => {
            let path = text(input, "notebook_path");
            ToolFacts::new(ToolKind::Edit, shown(path, "Edit notebook", "Edit")).at(path)
        }
        "Bash" | "PowerShell" => ToolFacts::new(ToolKind::Execute, text(input, "command").unwrap_or("Terminal")),
        "Monitor" => ToolFacts::new(ToolKind::Execute, text(input, "command").or_else(|| text(input, "description")).unwrap_or("Monitor")),
        "Glob" => {
            let path = text(input, "path");
            let parts: Vec<&str> = [Some("Find"), path, text(input, "pattern")].into_iter().flatten().collect();
            ToolFacts::new(ToolKind::Search, parts.join(" ")).at(path)
        }
        "Grep" => ToolFacts::new(ToolKind::Search, grep_title(input)),
        "ToolSearch" => ToolFacts::new(ToolKind::Search, trim(&format!("Tools {}", text(input, "query").unwrap_or("")))),
        "WebFetch" => ToolFacts::new(ToolKind::Fetch, text(input, "url").map_or_else(|| "Fetch".to_owned(), |url| format!("Fetch {url}"))),
        "WebSearch" => ToolFacts::new(ToolKind::Fetch, text(input, "query").map_or_else(|| "Web search".to_owned(), |query| format!("Search \"{query}\""))),
        "Agent" | "Task" => {
            let mut facts = ToolFacts::new(ToolKind::Think, text(input, "description").unwrap_or("Task"));
            facts.subagent = Some(subagent_launch(input));
            facts
        }
        "Skill" => ToolFacts::new(ToolKind::Other, trim(&format!("Skill {}", text(input, "skill").unwrap_or("")))),
        "ExitPlanMode" => ToolFacts::new(ToolKind::SwitchMode, "Ready to code?"),
        "EnterPlanMode" => ToolFacts::new(ToolKind::SwitchMode, "Enter plan mode"),
        _ => ToolFacts::new(ToolKind::Other, name),
    }
}

pub fn content_text(content: Option<&Value>) -> Option<String> {
    if let Some(text) = jstr(content) {
        return Some(text.to_owned());
    }
    let texts: Vec<&str> = jarr(content)?.iter().filter(|block| block_type(block) == Some("text")).filter_map(|block| jstr(jget(block, &["text"]))).collect();
    if texts.is_empty() { None } else { Some(texts.join("\n")) }
}

pub fn tool_result_text(name: &str, content: Option<&Value>, structured: Option<&Value>) -> Option<String> {
    if name == "Bash" || name == "PowerShell" {
        let (stdout, stderr) = (jstr(jget(structured, &["stdout"])), jstr(jget(structured, &["stderr"])));
        if let (Some(stdout), Some(stderr)) = (stdout, stderr)
            && !is_true(structured, "isImage")
            && jget(structured, &["backgroundTaskId"]).is_none()
        {
            let mut parts: Vec<String> = [stdout, stderr].into_iter().filter(|part| !part.is_empty()).map(str::to_owned).collect();
            if is_true(structured, "interrupted") {
                parts.push("[Command was aborted before completion]".to_owned());
            }
            if let Some(persisted) = jstr(jget(structured, &["persistedOutputPath"])) {
                parts.push(format!("[Output truncated: full output saved to {persisted}]"));
            }
            return Some(parts.join("\n"));
        }
    }
    content_text(content)
}

pub fn tool_result_images(content: Option<&Value>) -> Vec<ToolImage> {
    jarr(content)
        .into_iter()
        .flatten()
        .filter(|block| block_type(block) == Some("image") && jstr(jget(*block, &["source", "type"])) == Some("base64"))
        .filter_map(|block| {
            let data = jstring(jget(block, &["source", "data"])).filter(|data| !data.is_empty())?;
            Some(ToolImage { media_type: jstring(jget(block, &["source", "media_type"]))?, data })
        })
        .collect()
}

pub fn without_image_body(structured: Option<&Value>) -> Option<Value> {
    let file = jobj(jget(structured, &["file"])).filter(|file| file.get("base64").is_some_and(Value::is_string));
    let (Some(root), Some(file)) = (jobj(structured), file) else { return structured.cloned() };
    let mut rest = file.clone();
    rest.shift_remove("base64");
    let mut root = root.clone();
    root.insert("file".to_owned(), Value::Object(rest));
    Some(Value::Object(root))
}

#[derive(Clone)]
struct TaskState {
    subject: String,
    status: PlanStatus,
    active_form: Option<String>,
}

fn plan_status(value: Option<&str>) -> PlanStatus {
    match value {
        Some("in_progress") => PlanStatus::InProgress,
        Some("completed") => PlanStatus::Completed,
        _ => PlanStatus::Pending,
    }
}

fn todo_entries(input: Option<&Value>) -> Vec<PlanEntry> {
    jarr(jget(input, &["todos"]))
        .into_iter()
        .flatten()
        .filter_map(|todo| {
            let status = plan_status(jstr(jget(todo, &["status"])));
            let active = if status == PlanStatus::InProgress { jstring(jget(todo, &["activeForm"])) } else { None };
            let content = active.or_else(|| jstring(jget(todo, &["content"])))?;
            (!trim(&content).is_empty()).then_some(PlanEntry { content, status })
        })
        .collect()
}

#[derive(Default)]
pub struct ClaudePlan {
    tasks: IndexMap<String, TaskState>,
    creating: HashMap<String, Value>,
}

impl ClaudePlan {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tool_use(&mut self, name: &str, id: &str, input: Option<&Value>) -> Option<Vec<PlanEntry>> {
        match name {
            "TodoWrite" => Some(todo_entries(input)),
            "TaskCreate" => {
                self.creating.insert(id.to_owned(), input.filter(|input| !input.is_null()).cloned().unwrap_or_else(|| Value::Object(Map::new())));
                None
            }
            "TaskUpdate" => {
                let task_id = jstr(jget(input, &["taskId"]))?;
                let status = jstr(jget(input, &["status"]));
                if status == Some("deleted") {
                    self.tasks.shift_remove(task_id);
                    return Some(self.entries());
                }
                let existing = self.tasks.get(task_id).cloned();
                let subject = jstring(jget(input, &["subject"])).or_else(|| existing.as_ref().map(|task| task.subject.clone()))?;
                let active_form = jstring(jget(input, &["activeForm"])).or_else(|| existing.as_ref().and_then(|task| task.active_form.clone()));
                let status = if status.is_none() { existing.map_or(PlanStatus::Pending, |task| task.status) } else { plan_status(status) };
                self.tasks.insert(task_id.to_owned(), TaskState { subject, status, active_form });
                Some(self.entries())
            }
            _ => None,
        }
    }

    pub fn tool_result(&mut self, id: &str, content: Option<&Value>, structured: Option<&Value>) -> Option<Vec<PlanEntry>> {
        let input = self.creating.remove(id)?;
        let task_id = jstring(jget(structured, &["task", "id"])).or_else(|| {
            let text = content_text(content).unwrap_or_default();
            re!(r"^Task #([^\s\u{feff}]+) created successfully").group(trim(&text), 1)
        })?;
        let subject = jstring(jget(structured, &["task", "subject"])).or_else(|| jstring(jget(&input, &["subject"])))?;
        self.tasks.insert(task_id, TaskState { subject, status: PlanStatus::Pending, active_form: jstring(jget(&input, &["activeForm"])) });
        Some(self.entries())
    }

    fn entries(&self) -> Vec<PlanEntry> {
        self.tasks
            .values()
            .map(|task| PlanEntry {
                content: task.active_form.clone().filter(|_| task.status == PlanStatus::InProgress).unwrap_or_else(|| task.subject.clone()),
                status: task.status,
            })
            .collect()
    }
}

pub fn input_object(input: Option<&Value>) -> Value {
    Value::Object(jobj(input).cloned().unwrap_or_default())
}
