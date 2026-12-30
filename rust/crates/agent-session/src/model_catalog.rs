use std::any::Any;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use agent_core::AgentOptions;
use agent_protocol::{AgentKind, SessionConfigChoice, SessionConfigOption, config_by_category};
use futures::future::join_all;
use indexmap::IndexMap;
use jskit::rt::{self, Deferred, LocalFuture, boxed};
use jskit::{Result, time};
use serde::{Deserialize, Serialize};

use crate::Agents;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub agent: AgentKind,
    pub models: Vec<SessionConfigChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    pub updated_at: i64,
}

pub type OptionsProbe = Rc<dyn Fn(AgentKind) -> LocalFuture<Result<Option<AgentOptions>>>>;

#[derive(Clone)]
pub struct ModelCatalogInit {
    pub agents: Rc<Agents>,
    pub probe: OptionsProbe,
    pub restore: Option<Rc<dyn Fn() -> Vec<CatalogEntry>>>,
    pub persist: Option<Rc<dyn Fn(&CatalogEntry)>>,
    pub changed: Option<Rc<dyn Fn()>>,
    pub now: Option<Rc<dyn Fn() -> i64>>,
    pub stale_after_ms: Option<i64>,
}

impl ModelCatalogInit {
    pub fn new(agents: Rc<Agents>, probe: OptionsProbe) -> Self {
        ModelCatalogInit { agents, probe, restore: None, persist: None, changed: None, now: None, stale_after_ms: None }
    }
}

const DAY_MS: i64 = 24 * 3600 * 1000;

struct Report {
    reporter: Weak<dyn Any>,
    models: Vec<SessionConfigChoice>,
}

pub struct ModelCatalog {
    init: ModelCatalogInit,
    entries: RefCell<IndexMap<AgentKind, CatalogEntry>>,
    reported: RefCell<Vec<Report>>,
    refreshing: RefCell<Option<Deferred<()>>>,
}

impl ModelCatalog {
    pub fn new(init: ModelCatalogInit) -> Rc<Self> {
        let restored = init.restore.as_ref().map(|restore| restore()).unwrap_or_default();
        let entries = RefCell::new(restored.into_iter().map(|entry| (entry.agent, entry)).collect());
        Rc::new(ModelCatalog { init, entries, reported: RefCell::default(), refreshing: RefCell::new(None) })
    }

    fn now(&self) -> i64 {
        self.init.now.as_ref().map_or_else(time::now_ms, |now| now())
    }

    fn stale_after_ms(&self) -> i64 {
        self.init.stale_after_ms.unwrap_or(DAY_MS)
    }

    pub fn models(&self, agent: AgentKind) -> Vec<SessionConfigChoice> {
        self.entries.borrow().get(&agent).map(|entry| entry.models.clone()).unwrap_or_default()
    }

    pub fn default_model(&self, agent: AgentKind) -> Option<String> {
        self.entries.borrow().get(&agent).and_then(|entry| entry.default_model.clone())
    }

    pub fn known(&self) -> Vec<AgentKind> {
        let entries = self.entries.borrow();
        let kinds = self.init.agents.all().into_iter().map(|definition| definition.kind());
        kinds.filter(|agent| entries.get(agent).is_some_and(|entry| !entry.models.is_empty())).collect()
    }

    pub fn agent_of(&self, model: &str, prefer: Option<AgentKind>) -> Option<AgentKind> {
        let mut owners = self.known();
        owners.retain(|agent| self.entries.borrow()[agent].models.iter().any(|choice| choice.value == model));
        prefer.filter(|agent| owners.contains(agent)).or(owners.first().copied())
    }

    pub fn observe<Reporter: 'static>(&self, agent: AgentKind, config_options: &[SessionConfigOption], reporter: &Rc<Reporter>) {
        let Some(option) = config_by_category(Some(config_options), "model").filter(|option| !option.options.is_empty()) else { return };
        let reporter: Rc<dyn Any> = reporter.clone();
        {
            let mut reported = self.reported.borrow_mut();
            reported.retain(|report| report.reporter.strong_count() > 0);
            match reported.iter_mut().find(|report| std::ptr::addr_eq(report.reporter.as_ptr(), Rc::as_ptr(&reporter))) {
                Some(report) if report.models == option.options => return,
                Some(report) => report.models.clone_from(&option.options),
                None => reported.push(Report { reporter: Rc::downgrade(&reporter), models: option.options.clone() }),
            }
        }
        self.accept(agent, &option.options, self.default_model(agent));
    }

    fn accept(&self, agent: AgentKind, models: &[SessionConfigChoice], default_model: Option<String>) {
        let current = self.entries.borrow().get(&agent).cloned();
        let updated_at = self.now();
        let unchanged = current.as_ref().is_some_and(|current| current.models == models && current.default_model == default_model);
        if unchanged && current.is_some_and(|current| current.updated_at + self.stale_after_ms() / 2 > updated_at) {
            return;
        }
        let entry = CatalogEntry { agent, models: models.to_vec(), default_model, updated_at };
        self.entries.borrow_mut().insert(agent, entry.clone());
        if let Some(persist) = &self.init.persist {
            persist(&entry);
        }
        if let Some(changed) = self.init.changed.as_ref().filter(|_| !unchanged) {
            changed();
        }
    }

    pub fn refresh(self: &Rc<Self>) -> LocalFuture<()> {
        let refreshing = self.refreshing.borrow().clone().unwrap_or_else(|| {
            let probes: Vec<_> = self.init.agents.all().into_iter().map(|definition| self.probe(definition.kind())).collect();
            let done = Deferred::new();
            let (catalog, finished) = (self.clone(), done.clone());
            rt::spawn(async move {
                let _refreshed = rt::finally(move || {
                    catalog.refreshing.take();
                    finished.resolve(());
                });
                join_all(probes).await;
            });
            done
        });
        *self.refreshing.borrow_mut() = Some(refreshing.clone());
        boxed(async move { refreshing.wait().await })
    }

    fn probe(self: &Rc<Self>, agent: AgentKind) -> LocalFuture<()> {
        let now = self.now();
        let fresh = self.entries.borrow().get(&agent).is_some_and(|current| !current.models.is_empty() && now - current.updated_at < self.stale_after_ms());
        let probing = (!fresh).then(|| (self.init.probe)(agent));
        let catalog = self.clone();
        boxed(async move {
            let Some(probing) = probing else { return };
            let Ok(Some(options)) = probing.await else { return };
            if let Some(option) = config_by_category(Some(&options.config_options), "model").filter(|option| !option.options.is_empty()) {
                catalog.accept(agent, &option.options, Some(option.current_value.clone()));
            }
        })
    }
}
