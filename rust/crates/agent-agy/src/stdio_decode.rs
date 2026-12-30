use agent_core::uri::decode_uri;
use agent_protocol::strings::last_path_component;
use agent_protocol::{
    ElicitationMode, ElicitationRequest, JsonObject, PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest, PlanEntry, PlanStatus,
    SESSION_MODE, SessionCommand, SessionConfigChoice, SessionConfigOption, SessionMode, SessionUpdate, SubagentLaunch, ToolCallUpdate, ToolDiff, ToolImage,
    ToolInputFacts, ToolKind, ToolLocation, ToolStatus, TurnUsage, canonical_tool_name, jarr, jget, jint, jobj, jstr, jstring, t,
};
use jskit::text;
use serde_json::{Value, json};

use crate::tool_result::unwrapped_mcp_call;

const AGY_ACCEPT_EDITS: &str = "accept-edits";

pub fn mode_from_agy(id: &str) -> &str {
    if id == AGY_ACCEPT_EDITS { SESSION_MODE.accept_edits } else { id }
}

pub fn mode_to_agy(id: &str) -> &str {
    if id == SESSION_MODE.accept_edits { AGY_ACCEPT_EDITS } else { id }
}

fn attached_file(uri: Option<&str>, name: Option<&str>) -> Option<SessionUpdate> {
    let path = decode_uri(uri?.strip_prefix("file://")?).ok()?;
    let directory = name.unwrap_or("").ends_with('/') || path.ends_with('/');
    let trimmed = path.trim_end_matches('/');
    Some(SessionUpdate::UserFile { path: if trimmed.is_empty() { "/" } else { trimmed }.to_owned(), directory })
}

fn content_text(block: Option<&Value>) -> Option<String> {
    jstr(jget(block, &["type"])).filter(|kind| *kind == "text")?;
    jstring(jget(block, &["text"]))
}

pub fn decode_session_update(update: Option<&Value>) -> SessionUpdate {
    let kind = jstr(jget(update, &["sessionUpdate"])).unwrap_or("");
    match kind {
        "user_message_chunk" => {
            let content = jget(update, &["content"]);
            if let Some(text) = content_text(content) {
                return SessionUpdate::UserText { text, message_id: jstring(jget(update, &["messageId"])) };
            }
            if jstr(jget(content, &["type"])) == Some("image")
                && let (Some(data), Some(media_type)) = (jstring(jget(content, &["data"])), jstring(jget(content, &["mimeType"])))
            {
                return SessionUpdate::UserImage { media_type, data };
            }
            let uri = jstr(jget(content, &["uri"])).or_else(|| jstr(jget(content, &["resource", "uri"])));
            let name = jstr(jget(content, &["name"]));
            if let Some(file) = attached_file(uri, name) {
                return file;
            }
            name.or(uri).map_or(SessionUpdate::Other, |label| SessionUpdate::UserText { text: format!("@{label}"), message_id: None })
        }
        "agent_message_chunk" => content_text(jget(update, &["content"])).map_or(SessionUpdate::Other, |text| SessionUpdate::AgentText {
            text,
            message_id: jstring(jget(update, &["messageId"])),
            parent_tool_use_id: None,
        }),
        "agent_thought_chunk" => {
            content_text(jget(update, &["content"])).map_or(SessionUpdate::Other, |text| SessionUpdate::Thought { text, parent_tool_use_id: None })
        }
        "tool_call" | "tool_call_update" => {
            decode_tool_call(update).map_or(SessionUpdate::Other, |decoded| SessionUpdate::ToolCall { update: Box::new(decoded), created: kind == "tool_call" })
        }
        "available_commands_update" => SessionUpdate::Commands { commands: decode_commands(jget(update, &["availableCommands"])) },
        "current_mode_update" => {
            jstr(jget(update, &["currentModeId"])).map_or(SessionUpdate::Other, |mode_id| SessionUpdate::Mode { mode_id: mode_from_agy(mode_id).to_owned() })
        }
        "config_option_update" => SessionUpdate::ConfigOptions { options: decode_config_options(jget(update, &["configOptions"])) },
        "session_info_update" => SessionUpdate::SessionInfo { title: jstring(jget(update, &["title"])) },
        "usage_update" => match (jint(jget(update, &["used"])), jint(jget(update, &["size"]))) {
            (Some(used), Some(size)) if size > 0 => SessionUpdate::Usage { used, size, cost: None, rate_limit: None, breakdown: None },
            _ => SessionUpdate::Other,
        },
        "plan" => SessionUpdate::Plan { entries: decode_plan_entries(jget(update, &["entries"])) },
        _ => SessionUpdate::Other,
    }
}

fn decode_plan_entries(json: Option<&Value>) -> Vec<PlanEntry> {
    jarr(json)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let content = jstring(jget(entry, &["content"])).filter(|content| !text::trim(content).is_empty())?;
            let status = jstr(jget(entry, &["status"])).and_then(PlanStatus::parse).unwrap_or(PlanStatus::Pending);
            Some(PlanEntry { content, status })
        })
        .collect()
}

pub const AGY_SUBAGENT_TOOL: &str = "invoke_subagent";

fn subagent_launch(input: Option<&Value>) -> SubagentLaunch {
    let given = |key: &str| jstring(jget(input, &[key]));
    let prompt = given("Prompt");
    let task = given("Role").or_else(|| prompt.as_deref().map(|prompt| text::trim(prompt).split('\n').next().unwrap_or("").to_owned()));
    SubagentLaunch { kind: given("TypeName").or_else(|| given("Role")), task: task.filter(|task| !task.is_empty()), prompt, model: given("Model") }
}

const INPUT_SUMMARY_KEYS: [&str; 18] = [
    "description",
    "command",
    "CommandLine",
    "file_path",
    "Path",
    "AbsolutePath",
    "TargetFile",
    "path",
    "DirectoryPath",
    "SearchPath",
    "pattern",
    "Pattern",
    "Query",
    "query",
    "url",
    "Url",
    "skill",
    "title",
];
const INPUT_PATH_KEYS: [&str; 4] = ["file_path", "Path", "AbsolutePath", "TargetFile"];
const INPUT_NOTE_KEY: &str = "toolSummary";

fn input_summary(input: &JsonObject) -> Option<String> {
    let filled = |key: &str| jstr(input.get(key)).filter(|value| !value.is_empty());
    if let Some((key, value)) = INPUT_SUMMARY_KEYS.iter().find_map(|key| Some((key, filled(key)?))) {
        return Some(if INPUT_PATH_KEYS.contains(key) { last_path_component(value) } else { value }.to_owned());
    }
    let mut keys: Vec<&String> = input.keys().collect();
    keys.sort_by(|lhs, rhs| text::compare(lhs, rhs));
    keys.into_iter().filter(|key| *key != INPUT_NOTE_KEY).find_map(|key| filled(key)).or_else(|| filled(INPUT_NOTE_KEY)).map(str::to_owned)
}

pub fn agy_input_facts(raw_input: Option<&Value>) -> Option<ToolInputFacts> {
    let input = jobj(raw_input)?;
    let first = |keys: &[&str]| keys.iter().find_map(|key| jstring(input.get(*key)));
    let facts = ToolInputFacts {
        command: first(&["command", "CommandLine"]),
        path: first(&["file_path", "Path", "AbsolutePath", "TargetFile", "path"]),
        url: first(&["url", "Url"]),
        summary: input_summary(input),
    };
    (facts != ToolInputFacts::default()).then_some(facts)
}

pub fn decode_tool_call(json: Option<&Value>) -> Option<ToolCallUpdate> {
    let tool_call_id = jstring(jget(json, &["toolCallId"]))?;
    let given_name = jstr(jget(json, &["name"]));
    let given_input = jget(json, &["rawInput"]);
    let given_kind = jstr(jget(json, &["kind"])).and_then(ToolKind::parse);
    let (name, kind, raw_input) = match unwrapped_mcp_call(given_name, given_input) {
        None => (given_name.map(str::to_owned), given_kind, given_input.cloned()),
        Some(wrapped) => match wrapped.name {
            None => (None, given_kind, given_input.cloned()),
            Some(name) => (Some(name), Some(ToolKind::Other), Some(wrapped.input.unwrap_or_else(|| json!({})))),
        },
    };
    let mut texts = Vec::new();
    let mut images = Vec::new();
    let mut diffs = Vec::new();
    for block in jarr(jget(json, &["content"])).into_iter().flatten() {
        match jstr(jget(block, &["type"])) {
            Some("content") => {
                let inner = jget(block, &["content"]);
                texts.extend(content_text(inner));
                if jstr(jget(inner, &["type"])) == Some("image")
                    && let (Some(data), Some(media_type)) = (jstring(jget(inner, &["data"])), jstring(jget(inner, &["mimeType"])))
                    && !data.is_empty()
                {
                    images.push(ToolImage { media_type, data });
                }
            }
            Some("diff") => {
                if let (Some(path), Some(new_text)) = (jstring(jget(block, &["path"])), jstring(jget(block, &["newText"]))) {
                    diffs.push(ToolDiff { path, old_text: jstring(jget(block, &["oldText"])), new_text });
                }
            }
            _ => {}
        }
    }
    let locations: Vec<ToolLocation> = jarr(jget(json, &["locations"]))
        .into_iter()
        .flatten()
        .filter_map(|location| Some(ToolLocation { path: jstring(jget(location, &["path"]))?, line: jint(jget(location, &["line"])) }))
        .collect();
    Some(ToolCallUpdate {
        tool_call_id,
        subagent: (name.as_deref() == Some(AGY_SUBAGENT_TOOL)).then(|| subagent_launch(raw_input.as_ref())),
        name: name.as_deref().map(canonical_tool_name),
        title: jstring(jget(json, &["title"])),
        kind,
        status: jstr(jget(json, &["status"])).and_then(ToolStatus::parse),
        facts: agy_input_facts(raw_input.as_ref()),
        raw_input: raw_input.filter(|input| !input.is_null()),
        raw_output: jget(json, &["rawOutput"]).filter(|output| !output.is_null()).cloned(),
        text: (!texts.is_empty()).then(|| texts.join("\n")),
        images: (!images.is_empty()).then_some(images),
        diffs: (!diffs.is_empty()).then_some(diffs),
        locations: (!locations.is_empty()).then_some(locations),
        progress: None,
        parent_tool_use_id: None,
    })
}

pub fn decode_commands(json: Option<&Value>) -> Vec<SessionCommand> {
    jarr(json)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = jstr(jget(entry, &["name"])).filter(|name| !name.is_empty())?;
            Some(SessionCommand {
                name: name.strip_prefix('/').unwrap_or(name).to_owned(),
                description: jstring(jget(entry, &["description"])).unwrap_or_default(),
                hint: jstring(jget(entry, &["input", "hint"])),
            })
        })
        .collect()
}

pub fn decode_config_options(json: Option<&Value>) -> Vec<SessionConfigOption> {
    jarr(json)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = jstring(jget(entry, &["id"]))?;
            let current_value = jstr(jget(entry, &["currentValue"]))?;
            let category = jstring(jget(entry, &["category"]));
            let mode = category.as_deref().unwrap_or(&id) == "mode";
            let own = |value: &str| if mode { mode_from_agy(value) } else { value }.to_owned();
            let options = jarr(jget(entry, &["options"]))
                .into_iter()
                .flatten()
                .filter_map(|choice| {
                    let value = jstr(jget(choice, &["value"]))?;
                    Some(SessionConfigChoice {
                        value: own(value),
                        name: jstring(jget(choice, &["name"])).unwrap_or_else(|| value.to_owned()),
                        description: jstring(jget(choice, &["description"])),
                    })
                })
                .collect();
            Some(SessionConfigOption {
                name: jstring(jget(entry, &["name"])).unwrap_or_else(|| id.clone()),
                current_value: own(current_value),
                options,
                category,
                id,
            })
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecodedModes {
    pub current: Option<String>,
    pub modes: Vec<SessionMode>,
}

pub fn decode_modes(json: Option<&Value>) -> DecodedModes {
    let modes = jarr(jget(json, &["availableModes"]))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = jstr(jget(entry, &["id"]))?;
            Some(SessionMode {
                id: mode_from_agy(id).to_owned(),
                name: jstring(jget(entry, &["name"])).unwrap_or_else(|| id.to_owned()),
                description: jstring(jget(entry, &["description"])),
            })
        })
        .collect();
    DecodedModes { current: jstr(jget(json, &["currentModeId"])).map(|id| mode_from_agy(id).to_owned()), modes }
}

pub fn decode_permission_request(params: Option<&Value>) -> Option<PermissionRequest> {
    let call = decode_tool_call(jget(params, &["toolCall"]))?;
    let options = jarr(jget(params, &["options"]))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let option_id = jstring(jget(entry, &["optionId"]))?;
            let kind = jstr(jget(entry, &["kind"])).and_then(PermissionOptionKind::parse)?;
            Some(PermissionOption { name: jstring(jget(entry, &["name"])).unwrap_or_else(|| option_id.clone()), option_id, kind })
        })
        .collect();
    Some(PermissionRequest {
        tool_use_id: call.tool_call_id,
        tool_name: call.name.or_else(|| call.title.clone()).unwrap_or_else(|| t!("Tool")),
        title: call.title,
        kind: call.kind,
        input: call.raw_input.unwrap_or_else(|| json!({})),
        facts: call.facts,
        diffs: call.diffs,
        options,
        guard_reason: None,
        auto_approve: None,
    })
}

pub fn permission_outcome(decision: &PermissionDecision) -> Value {
    match decision {
        PermissionDecision::Selected { option_id, .. } => json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
        PermissionDecision::Cancelled => json!({ "outcome": { "outcome": "cancelled" } }),
    }
}

pub fn decode_elicitation(params: Option<&Value>) -> ElicitationRequest {
    ElicitationRequest {
        message: jstring(jget(params, &["message"])).unwrap_or_default(),
        mode: if jstr(jget(params, &["mode"])) == Some("url") { ElicitationMode::Url } else { ElicitationMode::Form },
        requested_schema: jget(params, &["requestedSchema"]).cloned(),
        url: jstring(jget(params, &["url"])),
    }
}

pub fn decode_turn_usage(json: Option<&Value>) -> Option<TurnUsage> {
    jobj(json)?;
    Some(TurnUsage {
        input_tokens: jint(jget(json, &["inputTokens"])),
        output_tokens: jint(jget(json, &["outputTokens"])),
        total_tokens: jint(jget(json, &["totalTokens"])),
        cached_read_tokens: jint(jget(json, &["cachedReadTokens"])),
    })
}
