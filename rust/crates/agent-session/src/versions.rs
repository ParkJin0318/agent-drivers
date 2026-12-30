use std::cmp::Ordering;
use std::sync::LazyLock;

use agent_core::{InspectRow, InspectSection};
use agent_protocol::{AgentKind, jget, jstring, t};
use indexmap::IndexMap;
use jskit::regex::RegexExt;
use jskit::{json, re, string_enum};
use serde::{Deserialize, Serialize};

const CLAUDE_WIRE: &str = include_str!("../coverage/claude-wire.json");
const AGY_WIRE: &str = include_str!("../coverage/agy-wire.json");
const LOCAL_TESTED_BUILD: &str = "b13145";

pub static TESTED_VERSIONS: LazyLock<IndexMap<AgentKind, String>> = LazyLock::new(|| {
    IndexMap::from([
        (AgentKind::Claude, census_version(CLAUDE_WIRE)),
        (AgentKind::Agy, census_version(AGY_WIRE)),
        (AgentKind::Local, LOCAL_TESTED_BUILD.to_owned()),
    ])
});

fn census_version(census: &str) -> String {
    json::parse(census).and_then(|wire| jstring(jget(&wire, &["source", "cli"]))).expect("the wire census names the CLI version it was read from")
}

string_enum! {
    pub enum VersionDrift { Same = "same", Newer = "newer", Older = "older", Unknown = "unknown" }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentVersionStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<String>,
    pub tested: String,
    pub drift: VersionDrift,
}

fn parts(version: &str) -> Option<[f64; 3]> {
    let pattern = re!(r"([0-9]+)\.([0-9]+)\.([0-9]+)");
    let groups = pattern.groups(version)?;
    let number = |index: usize| groups.get(index).and_then(|part| part.as_deref()).and_then(|part| part.parse().ok());
    Some([number(1)?, number(2)?, number(3)?])
}

pub fn compare_versions(lhs: &str, rhs: &str) -> Option<Ordering> {
    parts(lhs)?.partial_cmp(&parts(rhs)?)
}

pub fn version_status(agent: AgentKind, running: Option<&str>) -> AgentVersionStatus {
    let tested = TESTED_VERSIONS[&agent].clone();
    let drift = match running.and_then(|running| compare_versions(running, &tested)) {
        None => VersionDrift::Unknown,
        Some(Ordering::Equal) => VersionDrift::Same,
        Some(Ordering::Greater) => VersionDrift::Newer,
        Some(Ordering::Less) => VersionDrift::Older,
    };
    AgentVersionStatus { running: running.map(str::to_owned), tested, drift }
}

pub fn version_section(status: &AgentVersionStatus) -> InspectSection {
    let mut rows = vec![
        InspectRow { title: t!("Running version"), detail: None, trailing: Some(status.running.clone().unwrap_or_else(|| t!("Unknown"))) },
        InspectRow {
            title: t!("Tested version"),
            detail: Some(t!("The version this app's protocol support was verified against")),
            trailing: Some(status.tested.clone()),
        },
    ];
    match status.drift {
        VersionDrift::Newer => rows.push(InspectRow {
            title: t!("Newer than the tested version"),
            detail: Some(t!("If the protocol changed, some features may turn off or behave differently. Conversations still work.")),
            trailing: None,
        }),
        VersionDrift::Older => rows.push(InspectRow {
            title: t!("Older than the tested version"),
            detail: Some(t!("This version may lack features the app uses. Update the agent.")),
            trailing: None,
        }),
        VersionDrift::Same | VersionDrift::Unknown => {}
    }
    InspectSection { title: t!("Agent version"), rows }
}
