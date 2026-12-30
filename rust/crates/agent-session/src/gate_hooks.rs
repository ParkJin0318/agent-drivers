use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use agent_core::{AgentGateDialect, BROWSER_GATE_TOOL, GateCall, GateDecision, GateEntry, GateKind};
use agent_protocol::{SESSION_MODE, t};
use indexmap::IndexMap;
use jskit::Value;
use jskit::rt::Unsubscribe;

thread_local! {
    static SHARED: Rc<GateHooks> = GateHooks::new();
}

#[derive(Default)]
pub struct GateHooks {
    entries: RefCell<IndexMap<String, Rc<GateEntry>>>,
}

fn judged(entry: &GateEntry, call: &GateCall) -> Option<GateDecision> {
    let mode = call.mode.clone().or_else(|| entry.mode.as_ref().and_then(|mode| mode()));
    if call.tool_name == BROWSER_GATE_TOOL {
        return (mode.as_deref() != Some(SESSION_MODE.bypass)).then(|| GateDecision::ask(t!("Browser tools can post text outside, so asking.")));
    }
    (entry.judge)(&GateCall { mode, ..call.clone() })
}

impl GateHooks {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }

    pub fn shared() -> Rc<Self> {
        SHARED.with(Rc::clone)
    }

    pub fn register(self: &Rc<Self>, key: &str, entry: GateEntry) -> Unsubscribe {
        let entry = Rc::new(entry);
        self.entries.borrow_mut().insert(key.to_owned(), entry.clone());
        let (hooks, key) = (self.clone(), key.to_owned());
        Rc::new(move || {
            let mut entries = hooks.entries.borrow_mut();
            if entries.get(&key).is_some_and(|current| Rc::ptr_eq(current, &entry)) {
                entries.shift_remove(&key);
            }
        })
    }

    fn entry(&self, key: &str) -> Option<Rc<GateEntry>> {
        self.entries.borrow().get(key).cloned()
    }

    pub fn judge(&self, key: &str, call: &GateCall) -> Option<GateDecision> {
        let Some(entry) = self.entry(key) else { return Some(GateDecision::ask(t!("Couldn't find this session's gate, so asking."))) };
        let decision = catch_unwind(AssertUnwindSafe(|| judged(&entry, call)))
            .unwrap_or_else(|_| Some(GateDecision::ask(t!("The gate couldn't judge this call, so asking."))));
        match &decision {
            None => {
                if let Some(passed) = &entry.passed {
                    passed(call);
                }
            }
            Some(GateDecision { kind: GateKind::Ask, reason }) => {
                if let Some(asked) = &entry.asked {
                    asked(call, reason);
                }
            }
            Some(_) => {}
        }
        decision
    }

    pub fn answer(&self, key: &str, dialect: &dyn AgentGateDialect, payload: &Value) -> Value {
        if self.entry(key).is_none() {
            return dialect.output(Some(&GateDecision::ask(t!("Couldn't find this session's gate, so asking."))));
        }
        let Some(call) = dialect.call(payload) else {
            return dialect.output(Some(&GateDecision::ask(t!("Couldn't read the tool call, so asking."))));
        };
        dialect.output(self.judge(key, &call).as_ref())
    }
}
