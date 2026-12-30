mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_core::{AgentConnection, AgentOptions, AgentSessionSpec};
use agent_protocol::{AgentKind, SessionConfigChoice, SessionConfigOption};
use agent_session::testing::{FakeAgent, FakeAgentInit};
use agent_session::{BareSpec, CatalogEntry, ModelCatalog, ModelCatalogInit, ProbeInput, probe_agent_options};
use jskit::rt::{LocalFuture, ready};
use jskit::{Result, bail, err, time};
use support::{Seen, agents, run};

fn spec() -> BareSpec {
    BareSpec { cwd: "/tmp".into(), env: Default::default(), executable: "/bin/agent".into() }
}

fn choice(value: &str, name: &str) -> SessionConfigChoice {
    serde_json::from_value(jskit::value!({ "value": value, "name": name })).unwrap()
}

fn model_option_at(values: &[&str], current: &str) -> SessionConfigOption {
    SessionConfigOption {
        id: "model".into(),
        name: "Model".into(),
        category: Some("model".into()),
        current_value: current.into(),
        options: values.iter().map(|value| choice(value, &value.to_uppercase())).collect(),
    }
}

fn model_option(values: &[&str]) -> SessionConfigOption {
    model_option_at(values, values[0])
}

fn probe_input(kind: AgentKind, fake: &Rc<FakeAgent>) -> ProbeInput {
    let fake = fake.clone();
    ProbeInput { definition: agents().get(kind).unwrap(), spec: spec(), connection: Some(Rc::new(move |_, _| fake.clone())), timeout_ms: None }
}

#[test]
fn 세션을_열지_않고_연결에_묻는다_끝나면_프로세스를_남기지_않는다() {
    run(async {
        let fake = FakeAgent::new(FakeAgentInit::default());
        let options = probe_agent_options(probe_input(AgentKind::Claude, &fake)).await.unwrap();
        assert_eq!(*fake.calls.borrow(), ["options"]);
        let models = options.config_options.iter().find(|option| option.category.as_deref() == Some("model")).unwrap();
        assert_eq!(models.options.iter().map(|choice| choice.value.as_str()).collect::<Vec<_>>(), ["sonnet", "haiku"]);
        assert!(options.modes.iter().any(|mode| mode.id == "plan"));
        assert!(!fake.is_running());
    });
}

#[test]
fn 못_물으면_던지고_프로세스를_남기지_않는다() {
    run(async {
        let fake = FakeAgent::new(FakeAgentInit::default());
        fake.on_options.replace(Some(Rc::new(|| ready(Err(err!("Authentication required"))))));
        let failure = probe_agent_options(probe_input(AgentKind::Agy, &fake)).await.unwrap_err();
        assert!(failure.message().contains("Authentication required"));
        assert!(!fake.is_running());
    });
}

#[test]
fn claude_의_설정만_묻는_기동은_훅_팩_도구를_싣지_않고_기록도_남기지_않는다() {
    run(async {
        let bare = AgentSessionSpec { packs: vec!["/packs/a".into()], bare: true, ..AgentSessionSpec::new(AgentKind::Claude, "/tmp", "/bin/agent") };
        let command = agents().get(AgentKind::Claude).unwrap().command(&bare).unwrap();
        assert_eq!(
            command.argv,
            [
                "/bin/agent",
                "--output-format",
                "stream-json",
                "--verbose",
                "--input-format",
                "stream-json",
                "--include-partial-messages",
                "--replay-user-messages",
                "--permission-prompt-tool=stdio",
                "--no-session-persistence",
            ]
        );
    });
}

#[test]
fn agy_의_설정만_묻는_기동은_앱_폴더를_붙이지_않는다_떠_있는_세션이_그_폴더의_훅을_읽고_있다() {
    run(async {
        let bare = AgentSessionSpec { bare: true, ..AgentSessionSpec::new(AgentKind::Agy, "/tmp", "/bin/agent") };
        assert_eq!(agents().get(AgentKind::Agy).unwrap().command(&bare).unwrap().argv, ["/bin/agent", "acp"]);
    });
}

type Probe = Rc<dyn Fn(AgentKind) -> LocalFuture<Result<Option<AgentOptions>>>>;

struct Book {
    models: Rc<ModelCatalog>,
    persisted: Seen<CatalogEntry>,
    probed: Seen<AgentKind>,
    changes: Rc<Cell<usize>>,
}

impl Book {
    fn values(&self, agent: AgentKind) -> Vec<String> {
        self.models.models(agent).into_iter().map(|choice| choice.value).collect()
    }

    fn observe(&self, agent: AgentKind, options: &[SessionConfigOption]) {
        self.models.observe(agent, options, &Rc::new(()));
    }
}

fn catalog(probe: Option<Probe>, restore: Vec<CatalogEntry>, now: Option<Rc<dyn Fn() -> i64>>) -> Book {
    let (persisted, probed, changes) = (Seen::new(), Seen::new(), Rc::new(Cell::new(0)));
    let asked = probed.clone();
    let mut init = ModelCatalogInit::new(
        agents(),
        Rc::new(move |agent| {
            asked.push(agent);
            probe.as_ref().map_or_else(|| ready(Ok(None)), |probe| probe(agent))
        }),
    );
    init.restore = Some(Rc::new(move || restore.clone()));
    let kept = persisted.clone();
    init.persist = Some(Rc::new(move |entry: &CatalogEntry| kept.push(entry.clone())));
    let counted = changes.clone();
    init.changed = Some(Rc::new(move || counted.set(counted.get() + 1)));
    if now.is_some() {
        init.now = now;
    }
    Book { models: ModelCatalog::new(init), persisted, probed, changes }
}

fn restored(updated_at: i64) -> Vec<CatalogEntry> {
    vec![CatalogEntry { agent: AgentKind::Claude, models: vec![choice("opus", "Opus")], default_model: None, updated_at }]
}

#[test]
fn 떠_있는_세션이_알린_모델을_쥔다_바뀌었을_때만_알리고_남긴다() {
    run(async {
        let book = catalog(None, Vec::new(), None);
        assert_eq!(book.models.known(), []);
        book.observe(AgentKind::Agy, &[model_option(&["gemini"])]);
        book.observe(AgentKind::Agy, &[model_option(&["gemini"])]);
        assert_eq!(book.values(AgentKind::Agy), ["gemini"]);
        assert_eq!(book.models.known(), [AgentKind::Agy]);
        assert_eq!(book.changes.get(), 1);
        assert_eq!(book.persisted.len(), 1);
        book.observe(AgentKind::Claude, &[]);
        assert_eq!(book.models.known(), [AgentKind::Agy]);
    });
}

#[test]
fn 한_세션이_같은_목록을_다시_알리면_받지_않는다_다른_목록을_내는_두_세션_사이를_오가지_않는다() {
    run(async {
        let book = catalog(None, Vec::new(), None);
        let (first, second) = (Rc::new(1), Rc::new(2));
        let report = |values: &[&str], reporter: &Rc<i32>| book.models.observe(AgentKind::Claude, &[model_option(values)], reporter);
        report(&["opus"], &first);
        report(&["opus", "pinned"], &second);
        assert_eq!(book.changes.get(), 2);
        report(&["opus"], &first);
        report(&["opus", "pinned"], &second);
        report(&["opus"], &first);
        assert_eq!(book.values(AgentKind::Claude), ["opus", "pinned"]);
        assert_eq!(book.changes.get(), 2);
        assert_eq!(book.persisted.len(), 2);
        report(&["opus", "sonnet"], &first);
        assert_eq!(book.values(AgentKind::Claude), ["opus", "sonnet"]);
        assert_eq!(book.changes.get(), 3);
    });
}

#[test]
fn 바뀜을_들은_세션들이_제_목록을_다시_알려도_서로를_끝없이_부르지_않는다() {
    run(async {
        let sessions: Rc<Vec<Rc<Vec<&str>>>> = Rc::new(vec![Rc::new(vec!["opus"]), Rc::new(vec!["opus", "pinned"])]);
        let rounds = Rc::new(Cell::new(0));
        let made: Rc<RefCell<Option<Rc<ModelCatalog>>>> = Rc::default();
        let mut init = ModelCatalogInit::new(agents(), Rc::new(|_| ready(Ok(None))));
        let (heard, count, catalog) = (sessions.clone(), rounds.clone(), made.clone());
        init.changed = Some(Rc::new(move || {
            count.set(count.get() + 1);
            let models = catalog.borrow().clone().unwrap();
            for session in heard.iter() {
                models.observe(AgentKind::Claude, &[model_option(session)], session);
            }
        }));
        let models = ModelCatalog::new(init);
        made.replace(Some(models.clone()));
        for session in sessions.iter() {
            models.observe(AgentKind::Claude, &[model_option(session)], session);
        }
        assert_eq!(rounds.get(), 2);
        assert_eq!(models.models(AgentKind::Claude).iter().map(|choice| choice.value.as_str()).collect::<Vec<_>>(), ["opus", "pinned"]);
    });
}

#[test]
fn 모르는_에이전트만_묻는다_겹친_요청은_한_번_돌고_물은_지금_값이_기본_모델이다() {
    run(async {
        let probe: Probe =
            Rc::new(|_| ready(Ok(Some(AgentOptions { modes: Vec::new(), config_options: vec![model_option_at(&["gemini", "flash"], "flash")] }))));
        let book = catalog(Some(probe), restored(time::now_ms()), None);
        futures::join!(book.models.refresh(), book.models.refresh());
        assert_eq!(book.probed.all(), [AgentKind::Agy]);
        assert_eq!(book.models.known(), [AgentKind::Claude, AgentKind::Agy]);
        assert_eq!(book.models.default_model(AgentKind::Agy).as_deref(), Some("flash"));
        book.observe(AgentKind::Agy, &[model_option_at(&["gemini", "flash"], "gemini")]);
        assert_eq!(book.models.default_model(AgentKind::Agy).as_deref(), Some("flash"));
    });
}

#[test]
fn 묵은_값은_다시_묻고_못_물은_에이전트의_지난_값은_남긴다() {
    run(async {
        let now = Rc::new(Cell::new(1_000));
        let clock = now.clone();
        let probe: Probe = Rc::new(|agent| {
            Box::pin(async move {
                if agent == AgentKind::Claude {
                    bail!("로그인 전");
                }
                Ok(None)
            })
        });
        let book = catalog(Some(probe), restored(1_000), Some(Rc::new(move || clock.get())));
        book.models.refresh().await;
        assert_eq!(book.probed.all(), [AgentKind::Agy]);
        now.set(now.get() + 25 * 3600 * 1000);
        book.models.refresh().await;
        assert_eq!(book.probed.all(), [AgentKind::Agy, AgentKind::Claude, AgentKind::Agy]);
        assert_eq!(book.values(AgentKind::Claude), ["opus"]);
        assert_eq!(book.models.known(), [AgentKind::Claude]);
    });
}

#[test]
fn 모델_값의_주인_둘이_같은_값을_내면_prefer_가_없으면_정의한_차례의_앞이_이긴다() {
    run(async {
        let book = catalog(None, Vec::new(), None);
        book.observe(AgentKind::Claude, &[model_option(&["opus", "shared"])]);
        book.observe(AgentKind::Agy, &[model_option(&["gemini", "shared"])]);
        let owner = |model: &str, prefer: Option<AgentKind>| book.models.agent_of(model, prefer);
        assert_eq!(owner("gemini", None), Some(AgentKind::Agy));
        assert_eq!(owner("shared", None), Some(AgentKind::Claude));
        assert_eq!(owner("shared", Some(AgentKind::Agy)), Some(AgentKind::Agy));
        assert_eq!(owner("gemini", Some(AgentKind::Claude)), Some(AgentKind::Agy));
        assert_eq!(owner("없는-모델", None), None);
    });
}
