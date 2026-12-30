use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::rc::Rc;

use agent_core::paths::{basename, join, names_in, read_text};
use agent_core::promise::promise;
use agent_core::{
    AgentCliContext, AgentConnection, AgentDefinition, AgentError, AgentExtras, AgentFile, AgentGateDialect, AgentHistory, AgentHookDialect, AgentHookEdit,
    AgentHookNote, AgentHookReply, AgentLaunchCommand, AgentMcp, AgentPlaces, AgentRoots, AgentSessionSpec, AgentTerminal, AgentTerminalPacks, AgentTransport,
    AgentUsage, AgentUserScope, BROWSER_GATE_TOOL, GATE_HOOK_TIMEOUT_SECONDS, GateCall, GateDecision, GateKind, HistoryLatest, HistorySearch, RecordPlace,
    SessionOpen, SessionRecords, SessionStore, TerminalPackRow, TerminalPackState, TerminalPackSync, TokenLedgers, app_name, gate_hook_command, run_cli,
};
use agent_protocol::{
    AgentCapabilities, AgentKind, JsonObject, LocalTokenUsage, McpAction, McpServerState, SessionHistoryEntry, SessionSearchResult, canonical_tool_name, jget,
    jobj, jstr, jstring, t,
};
use jskit::rt::{self, LocalFuture};
use jskit::{Result, json, re, text, time};
use serde_json::{Value, json};

use crate::blanks::AgyBlanks;
use crate::connection::{AgyConnection, AgyConnectionInit};
use crate::conversation_db::{agy_subagent_spawns, agy_tool_results};
use crate::extras::{AgyExtras, agy_sandbox_enabled};
use crate::history::{latest_agy_session_in, search_agy_sessions};
use crate::paths::home_dir;
use crate::plugin::{AgyPluginState, AgyPluginSync, agy_pack_bins, agy_plugin_source, agy_plugin_state, sync_agy_plugins};
use crate::records::agy_session_records;
use crate::store::agy_session_store;
use crate::usage::{agy_token_ledgers, read_agy_monthly_usage};

const STDIO_SUBCOMMAND: &str = "acp";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgyAgentOptions {
    pub workspace: String,
    pub known_packs: Vec<String>,
    pub isolated_home: Option<String>,
}

pub fn agy_workspace(data_directory: &str) -> String {
    join(data_directory, &["agy-workspace"])
}

pub fn agy_isolated_home(data_directory: &str) -> String {
    join(data_directory, &["agy-isolated"])
}

fn agy_home(home: &str) -> String {
    join(home, &[".gemini"])
}

fn gate_tool_name(name: &str) -> String {
    match name {
        "run_command" | "send_command_input" => "Bash".to_owned(),
        "grep_search" => "Grep".to_owned(),
        "find_by_name" => "Glob".to_owned(),
        _ if name.starts_with("browser") => BROWSER_GATE_TOOL.to_owned(),
        _ => canonical_tool_name(name),
    }
}

fn searched(args: &JsonObject, pattern: &str, path: &str) -> JsonObject {
    let mut input = JsonObject::new();
    input.insert("pattern".to_owned(), jstr(args.get(pattern)).unwrap_or("").into());
    if let Some(path) = jstr(args.get(path)) {
        input.insert("path".to_owned(), path.into());
    }
    input
}

pub struct AgyGate;

impl AgentGateDialect for AgyGate {
    fn tool_name(&self, name: &str) -> String {
        gate_tool_name(name)
    }

    fn call(&self, payload: &Value) -> Option<GateCall> {
        let name = jstr(jget(payload, &["toolCall", "name"]))?;
        let mut args = jobj(jget(payload, &["toolCall", "args"])).cloned().unwrap_or_default();
        args.shift_remove("toolSummary");
        let cwd = jstring(args.get("Cwd")).or_else(|| jstring(jget(payload, &["cwd"])));
        let command = |key: &str| JsonObject::from_iter([("command".to_owned(), jstr(args.get(key)).unwrap_or("").into())]);
        let input = match name {
            "run_command" => command("CommandLine"),
            "send_command_input" => command("Input"),
            "grep_search" => searched(&args, "Query", "SearchPath"),
            "find_by_name" => searched(&args, "Pattern", "SearchDirectory"),
            _ => args,
        };
        Some(GateCall { tool_name: gate_tool_name(name), input, cwd, mode: None })
    }

    fn command(&self, input: &Value) -> Option<String> {
        ["CommandLine", "Input", "command"].into_iter().find_map(|key| jstring(jget(input, &[key])))
    }

    fn output(&self, decision: Option<&GateDecision>) -> Value {
        let Some(decision) = decision else { return Value::Null };
        json!({ "decision": if decision.kind == GateKind::Ask { "force_ask" } else { "deny" }, "reason": decision.reason })
    }

    fn hook_command(&self, command: &str) -> String {
        command.to_owned()
    }
}

pub fn prepare_agy_workspace(workspace: &str, hook: Option<&str>, packs: &[String], shadow: &[String]) -> Result<()> {
    let agents = join(workspace, &[".agents"]);
    fs::create_dir_all(&agents)?;
    let mut hooks = JsonObject::new();
    if let Some(hook) = hook {
        let handler = json!({ "type": "command", "command": hook, "timeout": GATE_HOOK_TIMEOUT_SECONDS });
        hooks.insert(app_name(), json!({ "PreToolUse": [{ "matcher": "*", "hooks": [handler] }] }));
    }
    let target = join(&agents, &["hooks.json"]);
    let staging = format!("{target}.{}.{}", std::process::id(), time::now_ms());
    let mut file = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o444).open(&staging)?;
    file.write_all(format!("{}\n", json::pretty(&hooks)).as_bytes())?;
    drop(file);
    fs::rename(&staging, &target)?;
    sync_agy_plugins(&AgyPluginSync { directory: join(&agents, &["plugins"]), packs: packs.to_vec(), shadow: shadow.to_vec() })?;
    drop_skill_links(&join(&agents, &["skills"]));
    Ok(())
}

fn drop_skill_links(skills: &str) {
    for entry in names_in(skills).unwrap_or_default() {
        let path = join(skills, &[&entry]);
        if fs::symlink_metadata(&path).is_ok_and(|stat| stat.is_symlink()) {
            let _ = fs::remove_file(&path);
        }
    }
}

pub fn agy_subagent_sessions(session_id: &str, data_root: &str) -> Vec<String> {
    agy_subagent_spawns(data_root, session_id).into_iter().map(|entry| entry.id).collect()
}

pub fn parse_agy_mcp_list(output: &str) -> Vec<McpServerState> {
    output
        .split('\n')
        .filter_map(|line| {
            let fields: Vec<&str> = re!(r"\s{2,}").split(text::trim(line)).flatten().collect();
            let [name, r#type, status, rest @ ..] = fields.as_slice() else { return None };
            if *name == "NAME" {
                return None;
            }
            let rest = rest.join(" ");
            let detail = [*r#type, &rest].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
            Some(McpServerState { name: (*name).to_owned(), status: (*status).to_owned(), detail: (!detail.is_empty()).then_some(detail) })
        })
        .collect()
}

fn agy_rule_files(cwd: &str) -> Vec<AgentFile> {
    let directory = join(cwd, &[".agents", "rules"]);
    let mut names = names_in(&directory).unwrap_or_default();
    names.retain(|name| name.ends_with(".md"));
    names.sort_by(|lhs, rhs| text::compare(lhs, rhs));
    names.iter().map(|name| AgentFile { path: join(&directory, &[name]), label: t!("Rule · {name}", name = name) }).collect()
}

const EDIT_TOOLS: [&str; 5] = ["write_file", "write_to_file", "replace_file_content", "multi_replace_file_content", "edit_file"];
const EDIT_PATH_KEYS: [&str; 4] = ["Path", "TargetFile", "AbsolutePath", "file_path"];

pub struct AgyHooks;

impl AgentHookDialect for AgyHooks {
    fn edit(&self, payload: &Value) -> Option<AgentHookEdit> {
        let name = jstr(jget(payload, &["toolCall", "name"]))?;
        if !EDIT_TOOLS.contains(&name) {
            return None;
        }
        let path = EDIT_PATH_KEYS.into_iter().find_map(|key| jstring(jget(payload, &["toolCall", "args", key])).filter(|path| !path.is_empty()))?;
        Some(AgentHookEdit { path, conversation: self.conversation(payload), subagent: None })
    }

    fn conversation(&self, payload: &Value) -> Option<String> {
        jstring(jget(payload, &["conversationId"]))
    }

    fn after_edit(&self, note: Option<&AgentHookNote>) -> AgentHookReply {
        AgentHookReply { code: 0, stdout: Some("{}\n".to_owned()), stderr: None, deferred: note.map(|_| true) }
    }

    fn inject(&self, note: Option<&str>) -> AgentHookReply {
        let reply = match note.filter(|note| !note.is_empty()) {
            Some(note) => json!({ "injectSteps": [{ "systemMessage": { "systemMessage": note } }] }),
            None => json!({}),
        };
        AgentHookReply { code: 0, stdout: Some(format!("{}\n", json::stringify(&reply))), ..Default::default() }
    }
}

fn agy_mcp_config(home: &str) -> String {
    join(&agy_home(home), &["config", "mcp_config.json"])
}

fn agy_user_plugins(home: &str) -> String {
    join(&agy_home(home), &["config", "plugins"])
}

fn terminal_pack_rows(home: &str, packs: &[String]) -> Vec<TerminalPackRow> {
    let directory = agy_user_plugins(home);
    let row = |pack: &String| {
        let name = basename(pack);
        let path = join(&directory, &[name]);
        let state = match agy_plugin_state(&path, Some(pack)) {
            AgyPluginState::Ours => TerminalPackState::Linked,
            AgyPluginState::Stale => TerminalPackState::Stale,
            AgyPluginState::Foreign => TerminalPackState::Blocked,
            AgyPluginState::Absent => TerminalPackState::Missing,
        };
        TerminalPackRow { name: name.to_owned(), state, path }
    };
    packs.iter().map(row).collect()
}

pub struct AgyTerminal;

impl AgentTerminal for AgyTerminal {
    fn has_mcp_server(&self, home: &str, name: &str) -> Option<bool> {
        let source = match read_text(&agy_mcp_config(home)) {
            Ok(source) => source,
            Err(error) => return (error.kind() == ErrorKind::NotFound).then_some(false),
        };
        let config = json::parse(&source).filter(|config| !config.is_null())?;
        Some(jobj(jget(&config, &["mcpServers"])).is_some_and(|servers| servers.contains_key(name)))
    }

    fn add_mcp_server(&self, name: &str, command: &[String]) -> Vec<String> {
        ["mcp", "add", name, "--"].into_iter().map(str::to_owned).chain(command.iter().cloned()).collect()
    }

    fn remove_mcp_hint(&self, name: &str) -> String {
        format!("agy mcp remove {name}")
    }

    fn packs(&self) -> Option<&dyn AgentTerminalPacks> {
        Some(self)
    }
}

impl AgentTerminalPacks for AgyTerminal {
    fn present(&self, home: &str) -> bool {
        Path::new(&agy_home(home)).exists()
    }

    fn directory(&self, home: &str) -> String {
        agy_user_plugins(home)
    }

    fn status(&self, home: &str, packs: &[String], _known: &[String]) -> Result<Vec<TerminalPackRow>> {
        Ok(terminal_pack_rows(home, packs))
    }

    fn sync(&self, home: &str, packs: &[String], _known: &[String]) -> Result<TerminalPackSync> {
        let directory = agy_user_plugins(home);
        let linked = |pack: &&String| agy_plugin_source(&join(&directory, &[basename(pack)])).as_ref() == Some(*pack);
        let before: HashSet<&str> = packs.iter().filter(linked).map(|pack| basename(pack)).collect();
        let result = sync_agy_plugins(&AgyPluginSync { directory: directory.clone(), packs: packs.to_vec(), shadow: Vec::new() })?;
        Ok(TerminalPackSync {
            rows: terminal_pack_rows(home, packs),
            created: result.written.into_iter().filter(|name| !before.contains(name.as_str())).collect(),
            removed: result.removed,
        })
    }
}

struct Agy {
    options: AgyAgentOptions,
}

impl Agy {
    fn isolated_home(&self, spec: &AgentSessionSpec) -> Option<String> {
        self.options.isolated_home.clone().filter(|_| spec.isolated)
    }

    fn data_root(&self, spec: &AgentSessionSpec) -> String {
        join(&self.isolated_home(spec).unwrap_or_else(|| agy_home(&home_dir(&spec.env))), &["antigravity-cli"])
    }
}

impl AgentDefinition for Agy {
    fn kind(&self) -> AgentKind {
        AgentKind::Agy
    }

    fn label(&self) -> String {
        "Antigravity".to_owned()
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities { ultrathink_keyword: false }
    }

    fn gate(&self) -> &dyn AgentGateDialect {
        &AgyGate
    }

    fn login_hint(&self) -> String {
        t!("You need to sign in to Antigravity (agy). Sign in from Terminal, then open it again.")
    }

    fn validate(&self, spec: &AgentSessionSpec) -> Result<()> {
        if spec.bare {
            return Ok(());
        }
        if spec.isolated && self.options.isolated_home.is_none() {
            return Err(AgentError::unsupported(t!("Antigravity wasn't given a place to start a session that skips your settings.")));
        }
        if spec.thinking_off {
            return Err(AgentError::unsupported(t!("Antigravity can't start a session with thinking turned off.")));
        }
        if spec.subagents.as_ref().is_some_and(|subagents| !subagents.is_empty()) {
            return Err(AgentError::unsupported(t!("Antigravity doesn't take session-only subagent definitions. Put them in the plugin's agents folder.")));
        }
        let blocks = spec.no_builtin_tools || spec.denied_tools.as_ref().is_some_and(|denied| !denied.is_empty());
        if blocks && spec.gate_command.is_none() {
            return Err(AgentError::unsupported(t!(
                "Antigravity's tools are blocked through the gate, so it can't start a session that removes tools without a gate."
            )));
        }
        Ok(())
    }

    fn command(&self, spec: &AgentSessionSpec) -> Result<AgentLaunchCommand> {
        let (cwd, mut env) = (spec.cwd.clone(), spec.env.clone());
        let mut argv = vec![spec.executable.clone(), STDIO_SUBCOMMAND.to_owned()];
        if spec.bare {
            return Ok(AgentLaunchCommand { argv, cwd, env });
        }
        let isolated = self.isolated_home(spec);
        let workspace = isolated.as_deref().map_or_else(|| self.options.workspace.clone(), |isolated| join(isolated, &["workspace"]));
        let loaded: HashSet<&str> = spec.packs.iter().map(|pack| basename(pack)).collect();
        let shadow: Vec<String> = self.options.known_packs.iter().filter(|name| !loaded.contains(name.as_str())).cloned().collect();
        prepare_agy_workspace(&workspace, gate_hook_command(self, spec).as_deref(), &spec.packs, &shadow)?;
        let mut path = agy_pack_bins(&spec.packs);
        if !path.is_empty() {
            path.extend(env.get("PATH").filter(|path| !path.is_empty()).cloned());
            env.insert("PATH".to_owned(), path.join(":"));
        }
        if let Some(isolated) = isolated {
            argv.extend(["--gemini-dir".to_owned(), isolated]);
        } else if agy_sandbox_enabled(&home_dir(&spec.env)) {
            argv.push("--sandbox".to_owned());
        }
        if let Some(persona) = spec.persona.clone().filter(|persona| !persona.is_empty()) {
            argv.extend(["--agent".to_owned(), persona]);
        }
        argv.extend(["--add-dir".to_owned(), workspace]);
        Ok(AgentLaunchCommand { argv, cwd, env })
    }

    fn connect(&self, spec: AgentSessionSpec, open: SessionOpen, transport: Option<Rc<dyn AgentTransport>>) -> Result<Rc<dyn AgentConnection>> {
        let mut session_params = JsonObject::new();
        if !spec.additional_directories.is_empty() {
            session_params.insert("additionalDirectories".to_owned(), json!(spec.additional_directories));
        }
        if let Some(append) = spec.system_prompt_append.as_ref().filter(|append| !spec.bare && !append.is_empty()) {
            session_params.insert("_meta".to_owned(), json!({ "antigravity": { "systemPrompt": { "append": append } } }));
        }
        let data_root = self.data_root(&spec);
        let (spawns_root, results_root) = (data_root.clone(), data_root.clone());
        Ok(AgyConnection::new(AgyConnectionInit {
            command: self.command(&spec)?,
            spec,
            open,
            session_params,
            data_root: Some(data_root),
            subagent_sessions: Rc::new(move |session_id| agy_subagent_sessions(session_id, &spawns_root)),
            tool_results: Some(Rc::new(move |session_id| agy_tool_results(&results_root, session_id))),
            transport,
            language_server: None,
            blanks: Some(AgyBlanks::shared()),
        }))
    }

    fn places(&self) -> &dyn AgentPlaces {
        self
    }

    fn mcp(&self) -> &dyn AgentMcp {
        self
    }

    fn history(&self) -> Option<&dyn AgentHistory> {
        Some(self)
    }

    fn sessions(&self, home: &str) -> Rc<dyn SessionStore> {
        agy_session_store(home)
    }

    fn usage(&self) -> Option<&dyn AgentUsage> {
        Some(self)
    }

    fn extras(&self) -> Option<&dyn AgentExtras> {
        Some(&AgyExtras)
    }

    fn hooks(&self) -> Option<&dyn AgentHookDialect> {
        Some(&AgyHooks)
    }

    fn terminal(&self) -> Option<&dyn AgentTerminal> {
        Some(&AgyTerminal)
    }
}

impl AgentPlaces for Agy {
    fn instruction_files(&self, roots: &AgentRoots) -> Vec<AgentFile> {
        let mut files = vec![
            AgentFile { path: join(&roots.home, &[".gemini", "AGENTS.md"]), label: t!("User") },
            AgentFile { path: join(&roots.cwd, &["AGENTS.md"]), label: t!("Project") },
            AgentFile { path: join(&roots.cwd, &["GEMINI.md"]), label: t!("Project · GEMINI") },
        ];
        files.extend(agy_rule_files(&roots.cwd));
        files
    }

    fn user_scopes(&self, home: &str) -> Vec<AgentUserScope> {
        vec![
            AgentUserScope { id: "~/.agents".to_owned(), title: t!("Global · Antigravity"), root: join(home, &[".agents"]) },
            AgentUserScope { id: "~/.gemini/config".to_owned(), title: t!("Global · Antigravity (gemini)"), root: join(&agy_home(home), &["config"]) },
        ]
    }

    fn settings_files(&self, roots: &AgentRoots) -> Vec<AgentFile> {
        vec![AgentFile { path: join(&roots.home, &[".gemini", "antigravity-cli", "settings.json"]), label: t!("User") }]
    }
}

impl AgentMcp for Agy {
    fn list(&self, context: &AgentCliContext) -> Option<LocalFuture<Result<Vec<McpServerState>>>> {
        let context = context.clone();
        Some(promise(async move {
            let res = run_cli(&context, &["mcp", "list"], 15_000).await?;
            Ok(if res.ok { parse_agy_mcp_list(&res.stdout) } else { Vec::new() })
        }))
    }

    fn action(&self, action: McpAction, server: &str) -> Option<Vec<String>> {
        (action != McpAction::Reconnect).then(|| vec!["mcp".to_owned(), action.to_string(), server.to_owned()])
    }
}

impl AgentHistory for Agy {
    fn search(&self, query: &str, options: HistorySearch) -> LocalFuture<Result<SessionSearchResult>> {
        rt::ready(Ok(search_agy_sessions(query, &options.home, options.limit)))
    }

    fn latest_in(&self, cwd: &str, options: &HistoryLatest) -> Result<Option<SessionHistoryEntry>> {
        Ok(latest_agy_session_in(cwd, &options.home, &options.excluding))
    }

    fn records(&self, place: &RecordPlace) -> Option<Rc<dyn SessionRecords>> {
        Some(agy_session_records(place))
    }
}

impl AgentUsage for Agy {
    fn plan(&self) -> bool {
        true
    }

    fn local_tokens(&self, home: &str, now: Option<i64>) -> Option<Result<LocalTokenUsage>> {
        Some(Ok(read_agy_monthly_usage(home, now)))
    }

    fn ledgers(&self, place: &RecordPlace) -> Option<Rc<dyn TokenLedgers>> {
        Some(agy_token_ledgers(place))
    }
}

pub fn agy_agent(options: AgyAgentOptions) -> Rc<dyn AgentDefinition> {
    Rc::new(Agy { options })
}
