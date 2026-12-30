mod support;

use std::fs;
use std::os::unix::fs::symlink;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use agent_agy::{
    AgyAgentOptions, AgyHooks, AgyPluginState, AgyPluginSync, AgyPluginSyncResult, AgyTerminal, agy_agent, agy_plugin_mark, agy_plugin_state,
    prepare_agy_workspace, sync_agy_plugins, write_agy_plugin,
};
use agent_core::{
    AgentErrorCode, AgentHookDialect, AgentHookEdit, AgentHookNote, AgentHookReply, AgentSessionSpec, AgentTerminal, AgentTerminalPacks, TerminalPackRow,
    agent_error_code,
};
use agent_protocol::AgentKind;
use serde_json::{Value, json};
use support::{PackOptions, exists, has, names, pack, pack_with, read, read_json, temporary, write};

const HOOKS: PackOptions = PackOptions { hooks: true, bin: false };

fn spec() -> AgentSessionSpec {
    AgentSessionSpec {
        env: [("HOME".to_owned(), "/home/me".to_owned()), ("PATH".to_owned(), "/usr/bin".to_owned())].into_iter().collect(),
        ..AgentSessionSpec::new(AgentKind::Agy, "/work", "/bin/agy")
    }
}

mod 팩_agy_플러그인 {
    use super::*;

    #[test]
    fn 복사해_짓는다_표식_매니페스트_agy_의_훅_팩_이름을_붙인_스킬과_하위_에이전트() {
        let root = temporary();
        let source = pack_with(&root, "acme-knowledge", HOOKS);
        let at = |parts: &[&str]| root.path(&[&["ws", "acme-knowledge"], parts].concat());
        let target = at(&[]);
        assert!(write_agy_plugin(&target, &source).unwrap());
        assert_eq!(read_json(&at(&["plugin.json"])), json!({ "name": "acme-knowledge", "version": "0.1.0", "description": "acme-knowledge 팩" }));
        assert!(read_json(&at(&["hooks.json"]))["acme-knowledge"].get("PostInvocation").is_some());
        assert!(exists(&at(&["hooks", "report.sh"])));
        assert_eq!(names(&at(&["skills"])), ["acme-knowledge-cli", "acme-knowledge-vault"]);
        assert_eq!(read(&at(&["skills", "acme-knowledge-cli", "SKILL.md"])), "---\nname: acme-knowledge-cli\ndescription: acme-knowledge cli\n---\n본문\n");
        assert!(!fs::symlink_metadata(at(&["skills"])).unwrap().is_symlink());
        assert_eq!(agy_plugin_state(&target, Some(&source)), AgyPluginState::Ours);
        assert_eq!(agy_plugin_state(&target, Some("/elsewhere/packs/acme-knowledge")), AgyPluginState::Stale);
    }

    #[test]
    fn 하위_에이전트의_정의는_agy_의_칸으로_다시_적는다_도구는_agy_의_이름_목록_모델은_뺀다() {
        let root = temporary();
        let source = pack(&root, "acme-knowledge");
        let at = |parts: &[&str]| root.path(&[&["ws", "acme-knowledge"], parts].concat());
        write_agy_plugin(&at(&[]), &source).unwrap();
        assert_eq!(names(&at(&["agents"])), ["acme-knowledge-reviewer.md", "acme-knowledge-writer.md"]);
        assert_eq!(
            read(&at(&["agents", "acme-knowledge-writer.md"])),
            [
                "---",
                "name: acme-knowledge-writer",
                "description: >-",
                "  위키 쪽을 쓴다: 지시문대로",
                "subagent: true",
                "mainAgent: false",
                "tools: [read_file, edit_file, write_file, run_command, manage_task, mcp_knowledge_search]",
                "---",
                "",
                "너는 쓰는 에이전트다.",
                "",
            ]
            .join("\n")
        );
        assert!(
            read(&at(&["agents", "acme-knowledge-reviewer.md"])).contains("tools: [read_file, edit_file, write_file, run_command, manage_task, search_web]")
        );
    }

    #[test]
    fn 지문이_같으면_다시_짓지_않고_팩이_바뀌면_다시_짓는다_없어진_스킬이_남지_않는다() {
        let root = temporary();
        let source = pack(&root, "acme");
        let at = |parts: &[&str]| root.path(&[&["ws", "acme"], parts].concat());
        let target = at(&[]);
        let built = || fs::metadata(at(&[&agy_plugin_mark()])).unwrap().modified().unwrap();
        assert!(write_agy_plugin(&target, &source).unwrap());
        let first = built();
        assert!(!write_agy_plugin(&target, &source).unwrap());
        assert_eq!(built(), first);
        fs::remove_dir_all(root.path(&["packs", "acme", "skills", "vault"])).unwrap();
        let skill = root.path(&["packs", "acme", "skills", "cli", "SKILL.md"]);
        write(&skill, "---\nname: cli\ndescription: 바뀐 설명입니다\n---\n");
        fs::File::options().write(true).open(&skill).unwrap().set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
        assert!(write_agy_plugin(&target, &source).unwrap());
        assert_eq!(names(&at(&["skills"])), ["acme-cli"]);
        assert!(read(&at(&["skills", "acme-cli", "SKILL.md"])).contains("바뀐 설명"));
    }

    #[test]
    fn 맞추기_우리_것만_쓰고_지운다_표식_없는_폴더는_막힘으로_알리고_싣지_않는_팩은_빈_플러그인으로_가린다() {
        let root = temporary();
        let directory = root.path(&["plugins"]);
        let at = |parts: &[&str]| root.path(&[&["plugins"], parts].concat());
        let knowledge = pack(&root, "acme-knowledge");
        let meeting = pack(&root, "acme-meeting");
        fs::create_dir_all(at(&["acme-meeting", "skills"])).unwrap();
        write(&at(&["acme-meeting", "plugin.json"]), "{}");
        fs::create_dir_all(at(&["swarm"])).unwrap();

        let shadow = vec!["acme-knowledge".to_owned(), "acme-calendar".to_owned()];
        let first = sync_agy_plugins(&AgyPluginSync { directory: directory.clone(), packs: vec![knowledge, meeting], shadow }).unwrap();
        assert_eq!(first, AgyPluginSyncResult { written: vec!["acme-knowledge".to_owned()], removed: Vec::new(), blocked: vec!["acme-meeting".to_owned()] });
        assert_eq!(read(&at(&["acme-meeting", "plugin.json"])), "{}");
        assert_eq!(names(&at(&["acme-calendar"])), [agy_plugin_mark(), "plugin.json".to_owned()]);
        assert_eq!(read_json(&at(&["acme-calendar", "plugin.json"]))["name"], "acme-calendar");

        let calendar = pack(&root, "acme-calendar");
        let second = sync_agy_plugins(&AgyPluginSync { directory, packs: vec![calendar], shadow: Vec::new() }).unwrap();
        assert_eq!(second.written, ["acme-calendar"]);
        assert_eq!(second.removed, ["acme-knowledge"]);
        assert!(exists(&at(&["acme-calendar", "skills", "acme-calendar-cli", "SKILL.md"])));
        assert_eq!(names(&at(&[])), ["acme-calendar", "acme-meeting", "swarm"]);
    }
}

mod 앱_폴더 {
    use super::*;

    #[test]
    fn 관문_훅과_팩의_플러그인을_쓰고_전에_두던_스킬_링크는_거둔다_사람이_둔_진짜_폴더는_둔다() {
        let root = temporary();
        let workspace = root.path(&["workspace"]);
        let at = |parts: &[&str]| root.path(&[&["workspace", ".agents"], parts].concat());
        let source = pack(&root, "acme");
        fs::create_dir_all(at(&["skills", "mine"])).unwrap();
        symlink(root.path(&["packs", "acme", "skills", "cli"]), at(&["skills", "acme-cli"])).unwrap();

        let hook = "/bin/acme session hook pre-tool-use --agent agy";
        prepare_agy_workspace(&workspace, Some(hook), &[source], &["acme-meeting".to_owned()]).unwrap();
        has(&read_json(&at(&["hooks.json"]))["agent-drivers"]["PreToolUse"][0], json!({ "matcher": "*", "hooks": [{ "command": hook }] }));
        assert_eq!(names(&at(&["plugins"])), ["acme", "acme-meeting"]);
        assert!(exists(&at(&["plugins", "acme", "skills", "acme-cli", "SKILL.md"])));
        assert_eq!(names(&at(&["skills"])), ["mine"]);

        prepare_agy_workspace(&workspace, None, &[], &[]).unwrap();
        assert_eq!(read_json(&at(&["hooks.json"])), json!({}));
        assert!(names(&at(&["plugins"])).is_empty());
    }
}

mod 실행_인자 {
    use super::*;

    #[test]
    fn 팩의_bin_을_path_앞에_얹고_싣지_않는_아는_팩을_가린다() {
        let root = temporary();
        let source = pack_with(&root, "acme", PackOptions { hooks: false, bin: true });
        let definition = agy_agent(AgyAgentOptions {
            workspace: root.path(&["ws"]),
            known_packs: vec!["acme".to_owned(), "acme-meeting".to_owned()],
            ..AgyAgentOptions::default()
        });
        let command = definition.command(&AgentSessionSpec { packs: vec![source], ..spec() }).unwrap();
        assert_eq!(command.argv, ["/bin/agy", "acp", "--add-dir", &root.path(&["ws"])]);
        assert_eq!(command.env["PATH"], format!("{}:/usr/bin", root.path(&["packs", "acme", "bin"])));
        assert_eq!(names(&root.path(&["ws", ".agents", "plugins"])), ["acme", "acme-meeting"]);
        assert_eq!(names(&root.path(&["ws", ".agents", "plugins", "acme-meeting"])), [agy_plugin_mark(), "plugin.json".to_owned()]);
    }

    #[test]
    fn 사람의_설정과_떨어진_세션은_앱의_데이터_폴더와_제_앱_폴더로_뜬다_자리를_받지_못했으면_거절한다() {
        let root = temporary();
        let isolated_home = root.path(&["agy-isolated"]);
        let options = AgyAgentOptions { workspace: root.path(&["ws"]), ..AgyAgentOptions::default() };
        let definition = agy_agent(AgyAgentOptions { isolated_home: Some(isolated_home.clone()), ..options.clone() });
        let isolated = AgentSessionSpec { isolated: true, gate_command: Some(Rc::new(|_| "/bin/acme".to_owned())), no_builtin_tools: true, ..spec() };
        definition.validate(&isolated).unwrap();
        let command = definition.command(&isolated).unwrap();
        assert_eq!(command.argv, ["/bin/agy", "acp", "--gemini-dir", &isolated_home, "--add-dir", &root.path(&["agy-isolated", "workspace"])]);
        assert!(!exists(&root.path(&["ws"])));
        assert!(exists(&root.path(&["agy-isolated", "workspace", ".agents", "hooks.json"])));

        let refused = agy_agent(options).validate(&isolated).unwrap_err();
        assert_eq!(agent_error_code(&refused), Some(AgentErrorCode::Unsupported));
        let refused = definition.validate(&AgentSessionSpec { thinking_off: true, ..spec() }).unwrap_err();
        assert_eq!(agent_error_code(&refused), Some(AgentErrorCode::Unsupported));
    }
}

mod 팩의_훅이_쓰는_말씨 {
    use super::*;

    fn empty() -> AgentHookReply {
        AgentHookReply { stdout: Some("{}\n".to_owned()), ..AgentHookReply::default() }
    }

    #[test]
    fn agy_파일을_쓴_호출만_읽고_고친_직후에는_글을_미루고_다음_훅이_싣는다() {
        let payload = |name: &str, args: Value| json!({ "conversationId": "c-1", "hookEventName": "PostToolUse", "toolCall": { "name": name, "args": args } });
        let edit = |path: &str| AgentHookEdit { path: path.to_owned(), conversation: Some("c-1".to_owned()), subagent: None };
        let written = payload("write_file", json!({ "Path": "/vault/wiki/a.html", "Content": "x" }));
        assert_eq!(AgyHooks.edit(&written), Some(edit("/vault/wiki/a.html")));
        assert_eq!(AgyHooks.edit(&payload("replace_file_content", json!({ "TargetFile": "/vault/wiki/b.html" }))), Some(edit("/vault/wiki/b.html")));
        assert_eq!(AgyHooks.edit(&payload("view_file", json!({ "AbsolutePath": "/vault/wiki/a.html" }))), None);
        assert_eq!(AgyHooks.conversation(&written).as_deref(), Some("c-1"));
        assert_eq!(AgyHooks.after_edit(None), empty());
        let note = AgentHookNote { text: "고칠 것".to_owned(), blocking: true };
        assert_eq!(AgyHooks.after_edit(Some(&note)), AgentHookReply { deferred: Some(true), ..empty() });
        let injected: Value = serde_json::from_str(&AgyHooks.inject(Some("고칠 것")).stdout.unwrap()).unwrap();
        assert_eq!(injected, json!({ "injectSteps": [{ "systemMessage": { "systemMessage": "고칠 것" } }] }));
        assert_eq!(AgyHooks.inject(None), empty());
    }
}

mod 터미널에_싣는_길 {
    use super::*;

    fn states(rows: &[TerminalPackRow]) -> Vec<(&str, &str)> {
        rows.iter().map(|row| (row.name.as_str(), row.state.as_str())).collect()
    }

    #[test]
    fn 사용자_범위의_mcp_서버_설정_파일을_읽어_보고_등록은_그_에이전트의_명령이다() {
        let home = temporary();
        let path = home.path(&[]);
        let config = home.path(&[".gemini", "config", "mcp_config.json"]);
        assert_eq!(AgyTerminal.has_mcp_server(&path, "knowledge"), Some(false));
        write(&config, json!({ "mcpServers": { "knowledge": { "command": "acme" } } }).to_string());
        assert_eq!(AgyTerminal.has_mcp_server(&path, "knowledge"), Some(true));
        assert_eq!(AgyTerminal.has_mcp_server(&path, "other"), Some(false));
        write(&config, "{\"mcpServers\": {");
        assert_eq!(AgyTerminal.has_mcp_server(&path, "knowledge"), None);
        let command = ["/bin/acme", "knowledge", "mcp"].map(str::to_owned);
        assert_eq!(AgyTerminal.add_mcp_server("knowledge", &command), ["mcp", "add", "knowledge", "--", "/bin/acme", "knowledge", "mcp"]);
    }

    #[test]
    fn agy_의_팩_쓰는_맥에서만_사용자_범위에_지어_놓고_남의_폴더는_막힘으로_알린다() {
        let home = temporary();
        let root = temporary();
        let path = home.path(&[]);
        let packs: &dyn AgentTerminalPacks = AgyTerminal.packs().unwrap();
        assert!(!packs.present(&path));
        fs::create_dir_all(home.path(&[".gemini"])).unwrap();
        assert!(packs.present(&path));
        let knowledge = pack_with(&root, "acme-knowledge", HOOKS);
        let meeting = pack(&root, "acme-meeting");
        let at = |parts: &[&str]| home.path(&[&[".gemini", "config", "plugins"], parts].concat());
        assert_eq!(packs.directory(&path), at(&[]));
        fs::create_dir_all(at(&["acme-meeting"])).unwrap();

        let both = [knowledge, meeting.clone()];
        assert_eq!(states(&packs.status(&path, &both, &[]).unwrap()), [("acme-knowledge", "missing"), ("acme-meeting", "blocked")]);
        let synced = packs.sync(&path, &both, &[]).unwrap();
        assert_eq!(synced.created, ["acme-knowledge"]);
        assert_eq!(states(&synced.rows), [("acme-knowledge", "linked"), ("acme-meeting", "blocked")]);
        assert!(exists(&at(&["acme-knowledge", "skills", "acme-knowledge-cli", "SKILL.md"])));
        assert!(exists(&at(&["acme-knowledge", "agents", "acme-knowledge-writer.md"])));
        assert_eq!(packs.sync(&path, &[meeting], &[]).unwrap().removed, ["acme-knowledge"]);
        assert!(!exists(&at(&["acme-knowledge"])));
    }
}
