use serde::{Deserialize, Serialize};

use crate::t;

jskit::string_enum! {
    pub enum BackgroundTaskState { Running = "running", Completed = "completed", Failed = "failed", Stopped = "stopped" }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTask {
    pub id: String,
    pub title: String,
    pub state: BackgroundTaskState,
    pub backgrounded: bool,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    #[serde(default, rename = "toolUseID", skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTaskUpdate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<BackgroundTaskState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backgrounded: Option<bool>,
    #[serde(default, rename = "toolUseID", skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

const KEPT: usize = 50;

/// `None` when the update changes nothing.
pub fn apply_background_update(tasks: &[BackgroundTask], update: &BackgroundTaskUpdate, at: i64) -> Option<Vec<BackgroundTask>> {
    use BackgroundTaskState::Running;
    let Some(index) = tasks.iter().position(|task| task.id == update.id) else {
        let state = update.state.unwrap_or(Running);
        let mut next = tasks.to_vec();
        next.push(BackgroundTask {
            id: update.id.clone(),
            title: update.title.clone()?,
            state,
            backgrounded: update.backgrounded.unwrap_or(true),
            started_at: at,
            finished_at: (state != Running).then_some(at),
            tool_use_id: update.tool_use_id.clone(),
            output_file: update.output_file.clone(),
            summary: update.summary.clone(),
        });
        while next.len() > KEPT {
            let done = next.iter().position(|task| task.state != Running).unwrap_or(0);
            next.remove(done);
        }
        return Some(next);
    };
    let previous = &tasks[index];
    let state = if previous.state == Running { update.state.unwrap_or(previous.state) } else { previous.state };
    let task = BackgroundTask {
        id: previous.id.clone(),
        title: update.title.clone().unwrap_or_else(|| previous.title.clone()),
        state,
        backgrounded: update.backgrounded.unwrap_or(previous.backgrounded),
        started_at: previous.started_at,
        finished_at: previous.finished_at.or_else(|| (state != Running).then_some(at)),
        tool_use_id: update.tool_use_id.clone().or_else(|| previous.tool_use_id.clone()),
        output_file: update.output_file.clone().or_else(|| previous.output_file.clone()),
        summary: update.summary.clone().or_else(|| previous.summary.clone()),
    };
    if task == *previous {
        return None;
    }
    let mut next = tasks.to_vec();
    next[index] = task;
    Some(next)
}

const FINISHED_SHOWN_MS: i64 = 10 * 60_000;

pub fn shown_background_tasks(tasks: &[BackgroundTask], now: i64) -> Vec<BackgroundTask> {
    use BackgroundTaskState::Running;
    let shown = || tasks.iter().filter(move |task| task.backgrounded && (task.state == Running || now - task.finished_at.unwrap_or(now) < FINISHED_SHOWN_MS));
    shown().filter(|task| task.state == Running).chain(shown().filter(|task| task.state != Running).rev()).cloned().collect()
}

pub fn background_headline(tasks: &[BackgroundTask]) -> String {
    let running: Vec<_> = tasks.iter().filter(|task| task.state == BackgroundTaskState::Running).collect();
    if let [only] = running.as_slice() {
        return only.title.clone();
    }
    if running.len() > 1 {
        return t!("{runningCount, plural, one {# background task} other {# background tasks}} running", runningCount = running.len());
    }
    let failed = tasks.iter().filter(|task| task.state == BackgroundTaskState::Failed).count();
    if failed > 0 {
        t!("{tasksCount, plural, one {# background task} other {# background tasks}} finished · {failed} failed", tasksCount = tasks.len(), failed = failed)
    } else {
        t!("{tasksCount, plural, one {# background task} other {# background tasks}} finished", tasksCount = tasks.len())
    }
}

pub fn stop_background_prompt(id: &str, title: &str) -> String {
    let id = if id.starts_with("tool:") { String::new() } else { format!(" (task id {id})") };
    format!(
        "Stop the background task you started earlier: `{title}`{id}. Use your own tool for stopping background tasks or shells, do not start anything new, and reply with one short line once it has stopped."
    )
}

pub fn stop_background_display(title: &str) -> String {
    t!("Please stop the background task · {title}", title = title)
}

pub fn stop_background_prompt_display(text: &str) -> Option<String> {
    use jskit::regex::RegexExt;
    jskit::re!(r"^Stop the background task you started earlier: `([\s\S]*?)`(?: \(task id [^)\n]*\))?\. Use your own tool for stopping ")
        .group(text, 1)
        .map(|title| stop_background_display(&title))
}

pub fn background_state_label(state: BackgroundTaskState) -> String {
    match state {
        BackgroundTaskState::Running => t!("Running"),
        BackgroundTaskState::Completed => t!("Finished"),
        BackgroundTaskState::Failed => t!("Failed"),
        BackgroundTaskState::Stopped => t!("Stopped"),
    }
}
