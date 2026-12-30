use std::collections::HashSet;
use std::path::{Path, PathBuf};

use agent_core::paths::{join, read_text};
use agent_core::promise::promise;
use agent_core::{
    AgentCliContext, AgentExtras, AgentHookItem, AgentPluginAction, AgentPluginItem, AgentReleaseNotes, AgentRoots, AgentSandboxState, AgentSkillItem,
    AgentSubagentItem, DoctorCommand, QUICK_TIMEOUT_MS, SandboxChoice, extract_hook_groups, parse_changelog, read_json_object, run_cli, scan_agents_dir,
    scan_skills_dir, sorted_entries, write_json_object,
};
use agent_protocol::{jarr, jbool, jget, jstring, t};
use jskit::rt::LocalFuture;
use jskit::{Result, json, re, text};
use serde_json::Value;

fn settings_path(home: &str) -> String {
    join(home, &[".gemini", "antigravity-cli", "settings.json"])
}

fn plugins_dir(home: &str) -> PathBuf {
    PathBuf::from(join(home, &[".gemini", "config", "plugins"]))
}

pub fn agy_sandbox_enabled(home: &str) -> bool {
    match read_json_object(Path::new(&settings_path(home))).get("sandbox") {
        Some(Value::Bool(enabled)) => *enabled,
        sandbox => jbool(jget(sandbox, &["enabled"])) == Some(true),
    }
}

fn plugin_item(item: &Value) -> Option<AgentPluginItem> {
    let skills: Vec<&str> = jarr(jget(item, &["skills"])).into_iter().flatten().filter_map(Value::as_str).collect();
    Some(AgentPluginItem {
        name: jstring(jget(item, &["name"]))?,
        enabled: jbool(jget(item, &["enabled"])) != Some(false),
        version: jstring(jget(item, &["version"])),
        source: jstring(jget(item, &["source"])),
        description: (!skills.is_empty()).then(|| t!("Skills: {skills}", skills = skills.join(", "))),
        path: jstring(jget(item, &["path"])),
    })
}

pub struct AgyExtras;

impl AgentExtras for AgyExtras {
    fn list_plugins(&self, context: &AgentCliContext) -> LocalFuture<Result<Vec<AgentPluginItem>>> {
        let context = context.clone();
        promise(async move {
            let res = run_cli(&context, &["plugin", "list", "--json"], QUICK_TIMEOUT_MS).await?;
            let listed = res.stdout.find('[').filter(|_| res.ok).and_then(|start| json::parse(&res.stdout[start..]));
            Ok(jarr(listed.as_ref()).into_iter().flatten().filter_map(plugin_item).collect())
        })
    }

    fn plugin_action(&self, action: AgentPluginAction, target: &str) -> Vec<String> {
        vec!["plugin".to_owned(), action.to_string(), target.to_owned()]
    }

    fn list_skills(&self, roots: &AgentRoots) -> Vec<AgentSkillItem> {
        let (cwd, home) = (PathBuf::from(join(&roots.cwd, &[])), PathBuf::from(join(&roots.home, &[])));
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        scan_skills_dir(&cwd.join(".agents/skills"), &t!("Project"), &mut out, &mut seen);
        scan_skills_dir(&home.join(".gemini/config/skills"), &t!("Global · gemini"), &mut out, &mut seen);
        scan_skills_dir(&home.join(".agents/skills"), &t!("User · agents"), &mut out, &mut seen);
        let plugins = plugins_dir(&roots.home);
        for plugin in sorted_entries(&plugins) {
            scan_skills_dir(&plugins.join(&plugin).join("skills"), &t!("Plugin · {plugin}", plugin = plugin), &mut out, &mut seen);
        }
        scan_skills_dir(&home.join(".gemini/antigravity-cli/builtin/skills"), &t!("Built-in"), &mut out, &mut seen);
        out
    }

    fn list_hooks(&self, roots: &AgentRoots) -> Vec<AgentHookItem> {
        let mut files = vec![
            (join(&roots.cwd, &[".agents", "hooks.json"]).into(), t!("Project")),
            (join(&roots.home, &[".gemini", "config", "hooks.json"]).into(), t!("Global")),
        ];
        let plugins = plugins_dir(&roots.home);
        for plugin in sorted_entries(&plugins) {
            let file = plugins.join(&plugin).join("hooks.json");
            if file.exists() {
                files.push((file, t!("Plugin · {plugin}", plugin = plugin)));
            }
        }
        let mut out = Vec::new();
        for (path, label) in files {
            for (hook_name, spec) in &read_json_object(&path) {
                if spec.is_object() && jbool(jget(spec, &["enabled"])) != Some(false) {
                    extract_hook_groups(Some(spec), &format!("{label} · {hook_name}"), &path.to_string_lossy(), &mut out);
                }
            }
        }
        out
    }

    fn list_agents(&self, context: &AgentCliContext, roots: &AgentRoots) -> LocalFuture<Result<Vec<AgentSubagentItem>>> {
        let (context, directory) = (context.clone(), PathBuf::from(join(&roots.cwd, &[".agents", "agents"])));
        promise(async move {
            let (mut out, mut seen) = (Vec::new(), HashSet::new());
            let res = run_cli(&context, &["agents"], 8_000).await?;
            for line in res.stdout.split('\n').filter(|_| res.ok) {
                let line = text::trim(line);
                if line.is_empty() || line.starts_with("NAME") || line.starts_with("No ") {
                    continue;
                }
                let mut columns = re!(r"\s{2,}|\t").split(line).flatten();
                let Some(name) = columns.next().filter(|name| !name.is_empty()) else { continue };
                if !seen.insert(name.to_owned()) {
                    continue;
                }
                let description = columns.collect::<Vec<_>>().join(" · ");
                let description = text::trim(&description);
                out.push(AgentSubagentItem {
                    name: name.to_owned(),
                    source: "agy".to_owned(),
                    description: (!description.is_empty()).then(|| description.to_owned()),
                    path: None,
                });
            }
            scan_agents_dir(&directory, &t!("Project"), &mut out, &mut seen);
            Ok(out)
        })
    }

    fn sandbox_state(&self, roots: &AgentRoots) -> AgentSandboxState {
        AgentSandboxState {
            mode: if agy_sandbox_enabled(&roots.home) { "enabled" } else { "disabled" }.to_owned(),
            path: settings_path(&roots.home),
            choices: vec![
                SandboxChoice {
                    value: "enabled".to_owned(),
                    label: t!("Turn on terminal sandbox"),
                    detail: t!("Limits the terminal with `--sandbox` starting with the next agy session"),
                },
                SandboxChoice { value: "disabled".to_owned(), label: t!("Turn off terminal sandbox"), detail: t!("Runs commands without sandbox limits") },
            ],
        }
    }

    fn set_sandbox_mode(&self, roots: &AgentRoots, mode: &str) -> Result<()> {
        let path = settings_path(&roots.home);
        let mut settings = read_json_object(Path::new(&path));
        settings.insert("sandbox".to_owned(), (mode == "enabled").into());
        write_json_object(Path::new(&path), &settings)
    }

    fn release_notes(&self, context: &AgentCliContext, roots: &AgentRoots) -> LocalFuture<Result<AgentReleaseNotes>> {
        let (context, cached) = (context.clone(), join(&roots.home, &[".gemini", "antigravity-cli", "cache", "CHANGELOG.md"]));
        promise(async move {
            let res = run_cli(&context, &["changelog"], 10_000).await?;
            if res.ok && !text::trim(&res.stdout).is_empty() {
                return Ok(parse_changelog(&res.stdout));
            }
            Ok(read_text(&cached).map(|notes| parse_changelog(&notes)).unwrap_or_default())
        })
    }

    fn doctor_command(&self, executable: &str) -> DoctorCommand {
        DoctorCommand { executable: executable.to_owned(), args: vec!["--version".to_owned()], label: t!("Check Antigravity CLI (agy --version)") }
    }
}
