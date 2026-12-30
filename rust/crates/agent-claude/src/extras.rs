use std::collections::HashSet;
use std::path::PathBuf;

use agent_core::paths::join;
use agent_core::{
    AgentCliContext, AgentExtras, AgentHookItem, AgentPluginAction, AgentPluginItem, AgentReleaseNotes, AgentRoots, AgentSandboxState, AgentSkillItem,
    AgentSubagentItem, DoctorCommand, QUICK_TIMEOUT_MS, ReleaseNoteLine, SandboxChoice, extract_hook_groups, read_json_object, run_cli, scan_agents_dir,
    scan_skills_dir, write_json_object,
};
use agent_protocol::{JsonObject, jarr, jget, jobj, jstring, parse_json, t};
use jskit::Result;
use jskit::rt::{self, LocalFuture, ready};
use jskit::text::trim;
use serde_json::Value;

pub struct ClaudeExtras;

fn sandbox_choices() -> Vec<SandboxChoice> {
    let choice = |value: &str, label: String, detail: String| SandboxChoice { value: value.to_owned(), label, detail };
    vec![
        choice("auto-allow", t!("Sandbox · Auto-allow"), t!("Doesn't ask about commands that run in the sandbox")),
        choice("regular", t!("Sandbox · Regular permissions"), t!("Runs in the sandbox and asks for permission as usual")),
        choice("disabled", t!("Turn off sandbox"), t!("Runs commands without a sandbox")),
    ]
}

fn in_claude(root: &str, name: &str) -> PathBuf {
    PathBuf::from(join(root, &[".claude", name]))
}

fn plugins(stdout: &str) -> Vec<AgentPluginItem> {
    let Some(at) = stdout.find(['[', '{']) else { return Vec::new() };
    let Some(parsed) = parse_json(&stdout[at..]) else { return Vec::new() };
    jarr(&parsed)
        .or_else(|| jarr(jget(&parsed, &["installed"])))
        .into_iter()
        .flatten()
        .filter_map(|item| {
            Some(AgentPluginItem {
                name: jstring(jget(item, &["id"])).or_else(|| jstring(jget(item, &["name"])))?,
                enabled: jget(item, &["enabled"]) != Some(&Value::Bool(false)),
                version: jstring(jget(item, &["version"])),
                source: jstring(jget(item, &["scope"])),
                description: None,
                path: jstring(jget(item, &["installPath"])),
            })
        })
        .collect()
}

impl AgentExtras for ClaudeExtras {
    fn list_plugins(&self, context: &AgentCliContext) -> LocalFuture<Result<Vec<AgentPluginItem>>> {
        let context = context.clone();
        rt::boxed(async move {
            let listed = run_cli(&context, &["plugin", "list", "--json"], QUICK_TIMEOUT_MS).await?;
            Ok(if listed.ok { plugins(&listed.stdout) } else { Vec::new() })
        })
    }

    fn plugin_action(&self, action: AgentPluginAction, target: &str) -> Vec<String> {
        vec!["plugin".to_owned(), action.as_str().to_owned(), target.to_owned()]
    }

    fn list_skills(&self, roots: &AgentRoots) -> Vec<AgentSkillItem> {
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        scan_skills_dir(&in_claude(&roots.cwd, "skills"), &t!("Project"), &mut out, &mut seen);
        scan_skills_dir(&in_claude(&roots.home, "skills"), &t!("User"), &mut out, &mut seen);
        out
    }

    fn list_hooks(&self, roots: &AgentRoots) -> Vec<AgentHookItem> {
        let mut out = Vec::new();
        let files = [
            (in_claude(&roots.home, "settings.json"), t!("User")),
            (in_claude(&roots.cwd, "settings.json"), t!("Project")),
            (in_claude(&roots.cwd, "settings.local.json"), t!("Local")),
        ];
        for (path, label) in files {
            extract_hook_groups(read_json_object(&path).get("hooks"), &label, &path.to_string_lossy(), &mut out);
        }
        out
    }

    fn list_agents(&self, _context: &AgentCliContext, roots: &AgentRoots) -> LocalFuture<Result<Vec<AgentSubagentItem>>> {
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        scan_agents_dir(&in_claude(&roots.cwd, "agents"), &t!("Project"), &mut out, &mut seen);
        scan_agents_dir(&in_claude(&roots.home, "agents"), &t!("User"), &mut out, &mut seen);
        ready(Ok(out))
    }

    fn sandbox_state(&self, roots: &AgentRoots) -> AgentSandboxState {
        let path = in_claude(&roots.home, "settings.json");
        let settings = read_json_object(&path);
        let on = |key: &str| jget(settings.get("sandbox"), &[key]) == Some(&Value::Bool(true));
        let mode = match (on("enabled"), on("autoAllowBashIfSandboxed")) {
            (true, true) => "auto-allow",
            (true, false) => "regular",
            _ => "disabled",
        };
        AgentSandboxState { mode: mode.to_owned(), path: path.to_string_lossy().into_owned(), choices: sandbox_choices() }
    }

    fn set_sandbox_mode(&self, roots: &AgentRoots, mode: &str) -> Result<()> {
        let path = in_claude(&roots.home, "settings.json");
        let mut settings = read_json_object(&path);
        let mut sandbox: JsonObject = jobj(settings.get("sandbox")).cloned().unwrap_or_default();
        sandbox.insert("enabled".to_owned(), Value::Bool(mode != "disabled"));
        sandbox.insert("autoAllowBashIfSandboxed".to_owned(), Value::Bool(mode == "auto-allow"));
        settings.insert("sandbox".to_owned(), Value::Object(sandbox));
        write_json_object(&path, &settings)
    }

    fn release_notes(&self, context: &AgentCliContext, _roots: &AgentRoots) -> LocalFuture<Result<AgentReleaseNotes>> {
        let context = context.clone();
        rt::boxed(async move {
            let shown = run_cli(&context, &["--version"], 5_000).await?;
            let version = shown.ok.then(|| trim(&shown.stdout).split('\n').next().unwrap_or("").to_owned());
            let lines = version
                .iter()
                .map(|version| ReleaseNoteLine { version: version.clone(), text: t!("Installed Claude Code version: {version}", version = version) })
                .collect();
            Ok(AgentReleaseNotes { version, lines })
        })
    }

    fn doctor_command(&self, executable: &str) -> DoctorCommand {
        DoctorCommand { executable: executable.to_owned(), args: vec!["doctor".to_owned()], label: t!("Claude diagnostics (claude doctor)") }
    }
}
