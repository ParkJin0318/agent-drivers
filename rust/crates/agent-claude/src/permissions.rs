use std::collections::HashSet;

use agent_protocol::{
    ElicitationMode, ElicitationRequest, JsonObject, PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest, jarr, jbool, jget, jobj,
    jstr, jstring, t, tc,
};
use jskit::json;
use jskit::text::trim;
use serde_json::{Value, json};

use crate::tools::tool_facts;

const ALLOW_ONCE: &str = "allow-once";
const ALLOW_ALWAYS: &str = "allow-with-updates";
const REJECT: &str = "reject";
const PLAN_PREFIX: &str = "exit-plan-";

#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeAnswer {
    pub result: Value,
    pub mode: Option<String>,
}

pub struct ClaudePermission {
    pub request: PermissionRequest,
    input: JsonObject,
    suggestions: Vec<Value>,
    is_plan: bool,
}

fn filled(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.is_empty())
}

fn rule_label(rule: &Value) -> Option<String> {
    let tool = jstr(jget(rule, &["toolName"]))?;
    Some(match jstr(jget(rule, &["ruleContent"])).filter(|content| !content.is_empty()) {
        None => tool.to_owned(),
        Some(content) => format!("{tool}({content})"),
    })
}

fn suggestion_label(suggestions: &[Value]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for update in suggestions {
        match jstr(jget(update, &["type"]))? {
            "addRules" => {
                if jstr(jget(update, &["behavior"])) != Some("allow") {
                    return None;
                }
                let rules: Vec<String> = jarr(jget(update, &["rules"])).into_iter().flatten().filter_map(rule_label).collect();
                if !rules.is_empty() {
                    parts.push(rules.join(", "));
                }
            }
            "setMode" => match jstr(jget(update, &["mode"])) {
                Some("acceptEdits") => parts.push(t!("edits in this session")),
                Some(mode) => parts.push(t!("{mode} mode", mode = mode)),
                None => {}
            },
            "addDirectories" => {
                let directories: Vec<&str> = jarr(jget(update, &["directories"])).into_iter().flatten().filter_map(Value::as_str).collect();
                if !directories.is_empty() {
                    parts.push(directories.join(", "));
                }
            }
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| t!("Don't ask again · {parts}", parts = parts.join(" · ")))
}

fn option(option_id: impl Into<String>, name: String, kind: PermissionOptionKind) -> PermissionOption {
    PermissionOption { option_id: option_id.into(), name, kind }
}

fn plan_options(modes: &HashSet<String>) -> Vec<PermissionOption> {
    let plan = |mode: &str, name: String, kind| option(format!("{PLAN_PREFIX}{mode}"), name, kind);
    let mut options = Vec::new();
    if modes.contains("auto") {
        options.push(plan("auto", t!("Approve · Continue in auto mode"), PermissionOptionKind::AllowAlways));
    }
    if modes.contains("bypassPermissions") {
        options.push(plan("bypassPermissions", t!("Approve · Continue and skip permissions"), PermissionOptionKind::AllowAlways));
    }
    if options.is_empty() {
        options.push(plan("acceptEdits", t!("Approve · Auto-allow edits"), PermissionOptionKind::AllowAlways));
    }
    options.push(plan("default", t!("Approve · Confirm each edit"), PermissionOptionKind::AllowOnce));
    options.push(option(REJECT, tc!("permissions", "Keep planning"), PermissionOptionKind::RejectOnce));
    options
}

const DENIED: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are doing and wait for the user to tell you how to proceed.";

const DENIED_WITH_REASON: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). To tell you how to proceed, the user said:";

fn deny(feedback: Option<&str>, interrupt: bool) -> Value {
    let said = trim(feedback.unwrap_or(""));
    if !said.is_empty() {
        return json!({ "behavior": "deny", "message": format!("{DENIED_WITH_REASON}\n{said}") });
    }
    let mut denied = json!({ "behavior": "deny", "message": DENIED });
    if interrupt {
        denied["interrupt"] = Value::Bool(true);
    }
    denied
}

pub fn claude_permission(request: &JsonObject, cwd: &str, modes: &HashSet<String>) -> ClaudePermission {
    let tool_name = jstring(request.get("tool_name")).unwrap_or_else(|| t!("Tool"));
    let input = jobj(request.get("input")).cloned().unwrap_or_default();
    let input_value = Value::Object(input.clone());
    let facts = tool_facts(&tool_name, Some(&input_value), cwd);
    let is_plan = tool_name == "ExitPlanMode";
    let suggestions = jarr(request.get("permission_suggestions")).cloned().unwrap_or_default();
    let suppressed = request.get("suppress_always_allow_rule") == Some(&Value::Bool(true));
    let always = if is_plan || suppressed || suggestions.is_empty() { None } else { suggestion_label(&suggestions) };
    let options = if is_plan {
        plan_options(modes)
    } else {
        let mut options = vec![option(ALLOW_ONCE, t!("Allow"), PermissionOptionKind::AllowOnce)];
        options.extend(always.map(|always| option(ALLOW_ALWAYS, always, PermissionOptionKind::AllowAlways)));
        options.push(option(REJECT, t!("Deny"), PermissionOptionKind::RejectOnce));
        options
    };
    let guarded = jstr(request.get("decision_reason_type")) == Some("hook");
    ClaudePermission {
        request: PermissionRequest {
            tool_use_id: jstring(request.get("tool_use_id")).unwrap_or_default(),
            tool_name,
            title: Some(filled(jstring(request.get("title"))).unwrap_or(facts.title)),
            kind: Some(facts.kind),
            input: input_value,
            facts: None,
            diffs: facts.diffs,
            options,
            guard_reason: filled(jstring(request.get("decision_reason")).filter(|_| guarded)),
            auto_approve: None,
        },
        input,
        suggestions,
        is_plan,
    }
}

impl ClaudePermission {
    pub fn answer(&self, decision: &PermissionDecision) -> ClaudeAnswer {
        let plain = |result: Value| ClaudeAnswer { result, mode: None };
        let PermissionDecision::Selected { option_id, feedback } = decision else { return plain(deny(None, true)) };
        if option_id == REJECT {
            return plain(deny(feedback.as_deref(), !self.is_plan));
        }
        if let Some(mode) = option_id.strip_prefix(PLAN_PREFIX) {
            let updates = json!([{ "type": "setMode", "mode": mode, "destination": "session" }]);
            return ClaudeAnswer {
                result: json!({ "behavior": "allow", "updatedInput": self.input, "updatedPermissions": updates }),
                mode: Some(mode.to_owned()),
            };
        }
        if option_id == ALLOW_ALWAYS {
            return plain(json!({ "behavior": "allow", "updatedInput": self.input, "updatedPermissions": self.suggestions }));
        }
        plain(json!({ "behavior": "allow", "updatedInput": self.input }))
    }
}

struct Question {
    question: String,
    header: Option<String>,
    multi_select: bool,
    options: Vec<(String, Option<String>)>,
}

fn question_key(index: usize) -> String {
    format!("question_{index}")
}

fn custom_key(index: usize) -> String {
    format!("question_{index}_custom")
}

fn questions(input: &JsonObject) -> Vec<Question> {
    jarr(input.get("questions"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let question = jstring(jget(entry, &["question"]))?;
            let options: Vec<_> = jarr(jget(entry, &["options"]))
                .into_iter()
                .flatten()
                .filter_map(|option| Some((jstring(jget(option, &["label"]))?, filled(jstring(jget(option, &["description"]))))))
                .collect();
            if options.is_empty() {
                return None;
            }
            Some(Question {
                question,
                header: filled(jstring(jget(entry, &["header"]))),
                multi_select: jbool(jget(entry, &["multiSelect"])) == Some(true),
                options,
            })
        })
        .collect()
}

pub struct ClaudeQuestion {
    pub elicitation: ElicitationRequest,
    input: JsonObject,
    asked: Vec<Question>,
}

pub fn ask_user_question(request: &JsonObject) -> Option<ClaudeQuestion> {
    let input = jobj(request.get("input")).cloned().unwrap_or_default();
    let asked = questions(&input);
    let single = asked.len() == 1;
    let first = asked.first()?;
    let mut properties = JsonObject::new();
    for (index, question) in asked.iter().enumerate() {
        let choices: Vec<Value> = question
            .options
            .iter()
            .map(|(label, description)| {
                let mut choice = json!({ "const": label, "title": label });
                if let Some(description) = description {
                    choice["description"] = json!(description);
                }
                choice
            })
            .collect();
        let mut field = json!({ "type": if question.multi_select { "array" } else { "string" } });
        if let Some(header) = &question.header {
            field["title"] = json!(header);
        }
        if !single {
            field["description"] = json!(question.question);
        }
        if question.multi_select {
            field["items"] = json!({ "anyOf": choices });
        } else {
            field["oneOf"] = Value::Array(choices);
        }
        properties.insert(question_key(index), field);
        let description = if question.multi_select {
            t!("Add an answer on top of your choices (optional).")
        } else {
            t!("Write your own answer or add to the one you chose (optional).")
        };
        properties.insert(custom_key(index), json!({ "type": "string", "title": t!("Your own answer"), "description": description }));
    }
    let elicitation = ElicitationRequest {
        message: if single { first.question.clone() } else { t!("Please answer the questions below.") },
        mode: ElicitationMode::Form,
        requested_schema: Some(json!({ "type": "object", "properties": properties })),
        url: None,
    };
    Some(ClaudeQuestion { elicitation, input, asked })
}

fn pick(value: &Value) -> Option<String> {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) => Some(json::display(value)).filter(|text| !text.is_empty()),
        _ => None,
    }
}

impl ClaudeQuestion {
    pub fn answer(&self, response: &Value) -> Value {
        let allow = |answers: JsonObject, annotations: JsonObject| {
            let mut updated = self.input.clone();
            updated.insert("answers".to_owned(), Value::Object(answers));
            if !annotations.is_empty() {
                updated.insert("annotations".to_owned(), Value::Object(annotations));
            }
            json!({ "behavior": "allow", "updatedInput": updated })
        };
        match jstr(jget(response, &["action"])) {
            Some("decline") => return allow(JsonObject::new(), JsonObject::new()),
            Some("accept") => {}
            _ => return deny(None, true),
        }
        let content = jget(response, &["content"]);
        let (mut answers, mut annotations) = (JsonObject::new(), JsonObject::new());
        for (index, question) in self.asked.iter().enumerate() {
            let own = jget(content, &[&custom_key(index)]);
            let custom = trim(jstr(own).unwrap_or(""));
            let mut picks: Vec<String> = match jget(content, &[&question_key(index)]) {
                Some(Value::Array(items)) => items.iter().filter_map(pick).collect(),
                value => value.and_then(pick).into_iter().collect(),
            };
            if question.multi_select {
                if !custom.is_empty() {
                    picks.push(custom.to_owned());
                }
                if !picks.is_empty() {
                    let quoted: Vec<String> =
                        picks.into_iter().map(|item| if item.contains(", ") || item.contains('"') { json::stringify(&item) } else { item }).collect();
                    answers.insert(question.question.clone(), Value::String(quoted.join(", ")));
                }
                continue;
            }
            let picked = picks.join(", ");
            if picked.is_empty() {
                if !custom.is_empty() {
                    answers.insert(question.question.clone(), json!(custom));
                }
                continue;
            }
            answers.insert(question.question.clone(), Value::String(picked));
            if !custom.is_empty() {
                annotations.insert(question.question.clone(), json!({ "notes": custom }));
            }
        }
        allow(answers, annotations)
    }
}

pub fn mcp_elicitation(request: &JsonObject) -> ElicitationRequest {
    let schema = jobj(request.get("requested_schema")).map(|schema| {
        let mut asked = schema.clone();
        asked.insert("type".to_owned(), json!("object"));
        asked.insert("properties".to_owned(), Value::Object(jobj(schema.get("properties")).cloned().unwrap_or_default()));
        Value::Object(asked)
    });
    ElicitationRequest {
        message: jstring(request.get("message")).unwrap_or_default(),
        mode: if jstr(request.get("mode")) == Some("url") { ElicitationMode::Url } else { ElicitationMode::Form },
        requested_schema: schema,
        url: jstring(request.get("url")),
    }
}
