use std::cell::RefCell;
use std::rc::Rc;

use agent_core::SessionOpened;
use agent_protocol::{
    BackgroundTaskUpdate, CompactionStatus, ElicitationRequest, NoticeSeverity, PermissionDecision, PermissionRequest, SessionConfigOption, SessionUpdate,
    SubagentLaunch, ToolCallUpdate, ToolKind, ToolStatus, TurnUsage,
};
use indexmap::{IndexMap, IndexSet};
use jskit::rt::Unsubscribe;
use jskit::{Result, Value};

use crate::{AgentSession, SessionEvent, SessionInteraction, TurnOrigin};

#[derive(Clone, Debug, PartialEq)]
pub struct ObservedTool {
    pub tool_call_id: String,
    pub name: Option<String>,
    pub kind: Option<ToolKind>,
    pub input: Option<Value>,
    pub result: Option<String>,
    pub failed: bool,
    pub parent_tool_use_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObservedTurn {
    pub stop_reason: Option<String>,
    pub usage: Option<TurnUsage>,
    pub duration_ms: Option<i64>,
    pub failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObservedCompaction {
    pub id: String,
    pub status: CompactionStatus,
    pub summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ObservedQuestion {
    Permission { permission: PermissionRequest },
    Elicitation { elicitation: ElicitationRequest },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObservedAnswer {
    pub request_id: String,
    pub kind: SessionInteraction,
    pub decision: Option<PermissionDecision>,
    pub response: Option<Value>,
    pub withdrawn: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObservedNotice {
    pub severity: NoticeSeverity,
    pub title: String,
    pub description: Option<String>,
}

pub trait SessionHooks {
    fn session_started(&self, _opened: &SessionOpened) -> Result<()> {
        Ok(())
    }
    fn session_ended(&self, _code: i32, _stderr_tail: &str) -> Result<()> {
        Ok(())
    }
    fn turn_started(&self, _origin: TurnOrigin) -> Result<()> {
        Ok(())
    }
    fn turn_ended(&self, _turn: ObservedTurn) -> Result<()> {
        Ok(())
    }
    fn tool_ended(&self, _tool: ObservedTool) -> Result<()> {
        Ok(())
    }
    fn subagent_started(&self, _tool_call_id: &str, _launch: &SubagentLaunch) -> Result<()> {
        Ok(())
    }
    fn subagent_ended(&self, _tool_call_id: &str, _launch: &SubagentLaunch, _failed: bool) -> Result<()> {
        Ok(())
    }
    fn compaction(&self, _compaction: ObservedCompaction) -> Result<()> {
        Ok(())
    }
    fn asked(&self, _request_id: &str, _question: ObservedQuestion) -> Result<()> {
        Ok(())
    }
    fn answered(&self, _answer: ObservedAnswer) -> Result<()> {
        Ok(())
    }
    fn background_task(&self, _update: &BackgroundTaskUpdate) -> Result<()> {
        Ok(())
    }
    fn config_changed(&self, _options: &[SessionConfigOption]) -> Result<()> {
        Ok(())
    }
    fn notice(&self, _notice: ObservedNotice) -> Result<()> {
        Ok(())
    }
}

fn merged_launch(known: Option<SubagentLaunch>, update: Option<SubagentLaunch>) -> Option<SubagentLaunch> {
    match (known, update) {
        (Some(known), Some(update)) => Some(SubagentLaunch {
            kind: update.kind.or(known.kind),
            task: update.task.or(known.task),
            prompt: update.prompt.or(known.prompt),
            model: update.model.or(known.model),
        }),
        (known, update) => update.or(known),
    }
}

fn merged_tool(known: Option<ToolCallUpdate>, update: ToolCallUpdate) -> ToolCallUpdate {
    let Some(known) = known else { return update };
    ToolCallUpdate {
        tool_call_id: update.tool_call_id,
        name: update.name.or(known.name),
        title: update.title.or(known.title),
        kind: update.kind.or(known.kind),
        status: update.status.or(known.status),
        raw_input: update.raw_input.or(known.raw_input),
        facts: update.facts.or(known.facts),
        raw_output: update.raw_output.or(known.raw_output),
        text: update.text.or(known.text),
        images: update.images.or(known.images),
        diffs: update.diffs.or(known.diffs),
        locations: update.locations.or(known.locations),
        progress: update.progress.or(known.progress),
        subagent: merged_launch(known.subagent, update.subagent),
        parent_tool_use_id: update.parent_tool_use_id.or(known.parent_tool_use_id),
    }
}

struct Observer {
    hooks: Rc<dyn SessionHooks>,
    tools: RefCell<IndexMap<String, ToolCallUpdate>>,
    ended: RefCell<IndexSet<String>>,
}

impl Observer {
    fn tool(&self, update: &ToolCallUpdate, replaying: bool) {
        let id = update.tool_call_id.as_str();
        let known = self.tools.borrow().get(id).cloned();
        let launched = known.as_ref().is_some_and(|tool| tool.subagent.is_some());
        let tool = merged_tool(known, update.clone());
        self.tools.borrow_mut().insert(id.to_owned(), tool.clone());
        if replaying {
            return;
        }
        if let Some(launch) = tool.subagent.as_ref().filter(|_| !launched) {
            let _ = self.hooks.subagent_started(id, launch);
        }
        if !matches!(tool.status, Some(ToolStatus::Completed | ToolStatus::Failed)) || !self.ended.borrow_mut().insert(id.to_owned()) {
            return;
        }
        let failed = tool.status == Some(ToolStatus::Failed);
        let _ = self.hooks.tool_ended(ObservedTool {
            tool_call_id: id.to_owned(),
            name: tool.name,
            kind: tool.kind,
            input: tool.raw_input,
            result: tool.text,
            failed,
            parent_tool_use_id: tool.parent_tool_use_id,
        });
        if let Some(launch) = &tool.subagent {
            let _ = self.hooks.subagent_ended(id, launch, failed);
        }
    }

    fn update(&self, update: &SessionUpdate, replaying: bool) -> Result<()> {
        match update {
            SessionUpdate::ToolCall { update, .. } => self.tool(update, replaying),
            _ if replaying => {}
            SessionUpdate::Compaction { id, status, summary, .. } => {
                self.hooks.compaction(ObservedCompaction { id: id.clone(), status: *status, summary: summary.clone() })?;
            }
            SessionUpdate::ConfigOptions { options } => self.hooks.config_changed(options)?,
            SessionUpdate::Notice { severity, title, description } => {
                self.hooks.notice(ObservedNotice { severity: *severity, title: title.clone(), description: description.clone() })?;
            }
            _ => {}
        }
        Ok(())
    }

    fn event(&self, event: &SessionEvent, replaying: bool) -> Result<()> {
        match event {
            SessionEvent::Opened { opened } => self.hooks.session_started(opened),
            SessionEvent::Exited { code, stderr_tail } => self.hooks.session_ended(*code, stderr_tail),
            SessionEvent::TurnOpened { origin } => self.hooks.turn_started(*origin),
            SessionEvent::TurnEnded { stop_reason, usage, duration_ms } => {
                self.hooks.turn_ended(ObservedTurn { stop_reason: Some(stop_reason.clone()), usage: *usage, duration_ms: *duration_ms, failure: None })
            }
            SessionEvent::TurnFailed { message } => self.hooks.turn_ended(ObservedTurn { failure: Some(message.clone()), ..ObservedTurn::default() }),
            SessionEvent::Permission { request_id, request } => self.hooks.asked(request_id, ObservedQuestion::Permission { permission: request.clone() }),
            SessionEvent::Elicitation { request_id, elicitation } => {
                self.hooks.asked(request_id, ObservedQuestion::Elicitation { elicitation: elicitation.clone() })
            }
            SessionEvent::Answered { request_id, interaction, decision, response, withdrawn } => self.hooks.answered(ObservedAnswer {
                request_id: request_id.clone(),
                kind: *interaction,
                decision: decision.clone(),
                response: response.clone(),
                withdrawn: *withdrawn,
            }),
            SessionEvent::BackgroundTask { update } => self.hooks.background_task(update),
            SessionEvent::Update { update } => self.update(update, replaying),
            _ => Ok(()),
        }
    }
}

pub fn observe_session(session: &Rc<AgentSession>, hooks: Rc<dyn SessionHooks>) -> Unsubscribe {
    let observer = Observer { hooks, tools: RefCell::default(), ended: RefCell::default() };
    let observed = Rc::downgrade(session);
    session.listen(move |event| {
        let replaying = observed.upgrade().is_some_and(|session| session.replaying());
        let _ = observer.event(event, replaying);
    })
}
