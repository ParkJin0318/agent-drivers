use std::sync::RwLock;

use agent_protocol::t;
use jskit::regex::RegexExt;
use jskit::{Result, bail, re};

const DEFAULT_APP_NAME: &str = "agent-drivers";

static CURRENT: RwLock<Option<String>> = RwLock::new(None);

pub fn set_app_name(name: &str) -> Result<()> {
    if !re!("^[a-z0-9][a-z0-9-]*$").test(name) || name.ends_with('\n') {
        bail!("{}", t!("The app name takes only lowercase letters, digits and hyphens: {name}", name = name));
    }
    *CURRENT.write().unwrap() = Some(name.to_owned());
    Ok(())
}

pub fn app_name() -> String {
    CURRENT.read().unwrap().clone().unwrap_or_else(|| DEFAULT_APP_NAME.to_owned())
}
