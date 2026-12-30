use agent_protocol::{SessionConfigChoice, SessionConfigOption, SessionMode, jarr, jbool, jget, jstring};
use serde_json::{Value, json};

pub const MODEL_CONFIG: &str = "model";
pub const EFFORT_CONFIG: &str = "effort";
pub const FAST_CONFIG: &str = "fast";
pub const ULTRACODE_CONFIG: &str = "ultracode";
pub const OUTPUT_STYLE_CONFIG: &str = "output_style";
pub const MODE_CONFIG: &str = "mode";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeModel {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
    pub resolved: Option<String>,
    pub efforts: Vec<String>,
    pub fast: bool,
    pub auto: bool,
}

pub fn decode_models(json: Option<&Value>) -> Vec<ClaudeModel> {
    jarr(json)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let value = jstring(jget(entry, &["value"]))?;
            let flag = |key: &str| jbool(jget(entry, &[key])) == Some(true);
            let levels = jarr(jget(entry, &["supportedEffortLevels"])).filter(|_| flag("supportsEffort"));
            Some(ClaudeModel {
                name: jstring(jget(entry, &["displayName"])).unwrap_or_else(|| value.clone()),
                description: jstring(jget(entry, &["description"])).filter(|description| !description.is_empty()),
                resolved: jstring(jget(entry, &["resolvedModel"])),
                efforts: levels.into_iter().flatten().filter_map(|level| level.as_str().map(str::to_owned)).collect(),
                fast: flag("supportsFastMode"),
                auto: flag("supportsAutoMode"),
                value,
            })
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeChoices {
    pub models: Vec<ClaudeModel>,
    pub model: String,
    pub effort: String,
    pub fast: bool,
    pub ultracode: bool,
    pub ultracode_available: bool,
    pub mode: String,
    pub allow_bypass: bool,
    pub output_styles: Option<Vec<String>>,
    pub output_style: Option<String>,
}

pub fn current_model(models: &[ClaudeModel], applied: Option<&str>, configured: Option<&str>) -> String {
    let same: Vec<&ClaudeModel> = match applied {
        None => models.iter().collect(),
        Some(applied) => models.iter().filter(|model| model.resolved.as_deref() == Some(applied) || model.value == applied).collect(),
    };
    if let Some(configured) = configured.filter(|configured| same.iter().any(|model| model.value == *configured)) {
        return configured.to_owned();
    }
    same.first().map_or_else(|| applied.unwrap_or("default").to_owned(), |model| model.value.clone())
}

pub fn model_of(choices: &ClaudeChoices) -> Option<&ClaudeModel> {
    choices.models.iter().find(|model| model.value == choices.model)
}

const MODE_SPECS: [(&str, &str, &str); 5] = [
    ("default", "Default", "Standard behavior, prompts for dangerous operations"),
    ("acceptEdits", "Accept Edits", "Auto-accept file edit operations"),
    ("plan", "Plan Mode", "Planning mode, no actual tool execution"),
    ("auto", "Auto", "Auto-approve safe operations, ask before irreversible ones"),
    ("bypassPermissions", "Bypass Permissions", "Bypass all permission checks"),
];

pub fn available_modes(choices: &ClaudeChoices) -> Vec<SessionMode> {
    let auto = model_of(choices).is_some_and(|model| model.auto);
    MODE_SPECS
        .iter()
        .filter(|(id, ..)| match *id {
            "auto" => auto || choices.mode == "auto",
            "bypassPermissions" => choices.allow_bypass || choices.mode == "bypassPermissions",
            _ => true,
        })
        .map(|(id, name, description)| SessionMode { id: (*id).to_owned(), name: (*name).to_owned(), description: Some((*description).to_owned()) })
        .collect()
}

fn effort_name(level: &str) -> String {
    let words = level.split(['_', '-']).map(|part| {
        let mut chars = part.chars();
        chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
    });
    words.collect::<Vec<_>>().join(" ")
}

fn choice(value: &str, name: &str, description: Option<&str>) -> SessionConfigChoice {
    SessionConfigChoice { value: value.to_owned(), name: name.to_owned(), description: description.map(str::to_owned) }
}

fn config(id: &str, name: &str, category: &str, current: &str, options: Vec<SessionConfigChoice>) -> SessionConfigOption {
    SessionConfigOption { id: id.to_owned(), name: name.to_owned(), category: Some(category.to_owned()), current_value: current.to_owned(), options }
}

fn on_off(id: &str, name: &str, description: &str, category: &str, enabled: bool) -> SessionConfigOption {
    config(id, name, category, if enabled { "on" } else { "off" }, vec![choice("off", "Off", None), choice("on", "On", Some(description))])
}

pub fn config_options(choices: &ClaudeChoices) -> Vec<SessionConfigOption> {
    let mut options = Vec::new();
    let model = model_of(choices);
    if !choices.models.is_empty() {
        let mut listed: Vec<_> = choices.models.iter().map(|entry| choice(&entry.value, &entry.name, entry.description.as_deref())).collect();
        if model.is_none() {
            listed.push(choice(&choices.model, &choices.model, None));
        }
        options.push(config(MODEL_CONFIG, "Model", "model", &choices.model, listed));
    }
    let efforts = model.map_or(&[][..], |model| &model.efforts);
    if !efforts.is_empty() {
        let current = if choices.effort != "default" && efforts.contains(&choices.effort) { &choices.effort } else { "default" };
        let levels = std::iter::once(choice("default", "Default", None)).chain(efforts.iter().map(|level| choice(level, &effort_name(level), None)));
        options.push(config(EFFORT_CONFIG, "Effort", "thought_level", current, levels.collect()));
    }
    if model.is_some_and(|model| model.fast) {
        options.push(on_off(FAST_CONFIG, "Fast mode", "Faster responses on supported models", "speed", choices.fast));
    }
    if choices.ultracode_available && efforts.iter().any(|level| level == "xhigh") {
        options.push(on_off(ULTRACODE_CONFIG, "Ultracode", "Dynamic workflows on every task, at any effort level", "model_config", choices.ultracode));
    }
    let styles = choices.output_styles.as_deref().unwrap_or_default();
    if styles.len() >= 2 {
        let current = choices.output_style.as_ref().filter(|style| styles.contains(style)).unwrap_or(&styles[0]);
        let listed = styles.iter().map(|style| choice(style, if style == "default" { "Default" } else { style }, None)).collect();
        options.push(config(OUTPUT_STYLE_CONFIG, "Output style", "output_style", current, listed));
    }
    let modes = available_modes(choices).iter().map(|mode| choice(&mode.id, &mode.name, mode.description.as_deref())).collect();
    options.push(config(MODE_CONFIG, "Mode", "mode", &choices.mode, modes));
    options
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeChange {
    pub requests: Vec<Value>,
    pub next: ClaudeChoices,
}

fn flag_settings(settings: Value) -> Value {
    json!({ "subtype": "apply_flag_settings", "settings": settings })
}

pub fn change_requests(choices: &ClaudeChoices, config_id: &str, value: &str) -> Option<ClaudeChange> {
    let mut next = choices.clone();
    let requests = match config_id {
        MODEL_CONFIG => {
            next.model = value.to_owned();
            if let Some(model) = model_of(&next).cloned() {
                if next.effort != "default" && !model.efforts.contains(&next.effort) {
                    next.effort = "default".to_owned();
                }
                if !model.fast {
                    next.fast = false;
                }
                if !model.auto && next.mode == "auto" {
                    next.mode = "acceptEdits".to_owned();
                }
            }
            let mut requests = vec![json!({ "subtype": "set_model", "model": value })];
            if next.mode != choices.mode {
                requests.push(json!({ "subtype": "set_permission_mode", "mode": next.mode }));
            }
            requests
        }
        EFFORT_CONFIG => {
            if value != "default" && !model_of(choices).is_some_and(|model| model.efforts.iter().any(|level| level == value)) {
                return None;
            }
            next.effort = value.to_owned();
            let effort_level = (value != "default").then_some(value);
            vec![flag_settings(if choices.ultracode {
                json!({ "effortLevel": effort_level, "ultracode": true })
            } else {
                json!({ "effortLevel": effort_level })
            })]
        }
        FAST_CONFIG => {
            next.fast = switched(value)?;
            let mut requests = vec![flag_settings(json!({ "fastMode": false }))];
            if next.fast {
                requests.push(flag_settings(json!({ "fastMode": true })));
            }
            requests
        }
        ULTRACODE_CONFIG => {
            next.ultracode = switched(value)?;
            let effort_level = (choices.effort != "default").then_some(&choices.effort);
            vec![flag_settings(json!({ "effortLevel": effort_level, "ultracode": next.ultracode }))]
        }
        OUTPUT_STYLE_CONFIG => {
            if !choices.output_styles.iter().flatten().any(|style| style == value) {
                return None;
            }
            next.output_style = Some(value.to_owned());
            vec![flag_settings(json!({ "outputStyle": value }))]
        }
        MODE_CONFIG => {
            next.mode = value.to_owned();
            if !available_modes(&next).iter().any(|mode| mode.id == value) {
                return None;
            }
            vec![json!({ "subtype": "set_permission_mode", "mode": value })]
        }
        _ => return None,
    };
    Some(ClaudeChange { requests, next })
}

fn switched(value: &str) -> Option<bool> {
    match value {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}
