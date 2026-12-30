use std::fs;
use std::path::PathBuf;

use agent_drivers::coverage::{
    CoverageGroup, CoverageProblem, CoverageRow, CoverageRows, CoverageRule, CoverageStatus, ProtoMethod, agy_coverage, agy_hook_events, agy_token,
    census_diff, check_coverage, claude_coverage, claude_token, claude_wire_census, coverage_counts, coverage_of, each, emulated, excluded, help_flags, hosted,
    hosted_problems, proto_service_methods, wired,
};
use indexmap::IndexMap;
use serde_json::Value;

const LEDGER: &str = "crates/agent-drivers/src/coverage/ledger.rs";
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

type Tables = IndexMap<&'static str, CoverageGroup>;

fn coverage_file(name: &str) -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../agent-session/coverage")).join(name)
}

fn read(name: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(coverage_file(name)).unwrap()).unwrap()
}

fn items(snapshot: &Value, group: &str) -> Vec<String> {
    let items = snapshot.get(group).and_then(Value::as_array).into_iter().flatten();
    items.map(|item| item.as_str().unwrap().to_owned()).collect()
}

fn agy_tables() -> (Value, Tables) {
    let mut snapshot = read("agy-wire.json");
    let mut table = agy_coverage();
    let rpc = &mut table["rpc"];
    if coverage_file("agy-rpc.local.json").exists() {
        if coverage_file("agy-rpc-ledger.local.json").exists() {
            let local: CoverageGroup = serde_json::from_value(read("agy-rpc-ledger.local.json")).unwrap();
            rpc.rows.extend(local.rows);
            rpc.rules.extend(local.rules);
        }
        snapshot["rpc"] = read("agy-rpc.local.json")["rpc"].clone();
    } else {
        snapshot["rpc"] = rpc.rows.keys().cloned().collect();
    }
    (snapshot, table)
}

fn report(problems: &[CoverageProblem]) -> String {
    problems.iter().map(|problem| format!("{} · {}: {}", problem.group, problem.item, problem.problem)).collect::<Vec<_>>().join("\n")
}

fn problems_of(snapshot: &Value, table: &Tables, token: fn(&str, &str) -> String) -> Vec<CoverageProblem> {
    table.iter().flat_map(|(name, group)| check_coverage(name, &items(snapshot, name), group, &|item| token(name, item))).collect()
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn itself(item: &str) -> String {
    item.to_owned()
}

fn rule(pattern: &str, note: &str) -> CoverageRule {
    CoverageRule { pattern: pattern.to_owned(), row: excluded(note) }
}

fn lines(problems: &[CoverageProblem]) -> Vec<String> {
    problems.iter().map(|problem| format!("{}: {}", problem.item, problem.problem)).collect()
}

fn rows<const N: usize>(rows: [(&str, CoverageRow); N]) -> CoverageRows {
    rows.into_iter().map(|(name, row)| (name.to_owned(), row)).collect()
}

fn group<const N: usize>(of: [(&str, CoverageRow); N]) -> CoverageGroup {
    CoverageGroup { rows: rows(of), rules: Vec::new() }
}

mod 기준표 {
    use super::*;

    #[test]
    fn claude_의_선의_모든_항목에_줄이_있고_자리가_맞다() {
        assert_eq!(report(&problems_of(&read("claude-wire.json"), &claude_coverage(), claude_token)), "");
    }

    #[test]
    fn agy_의_선의_모든_항목에_줄이_있고_자리가_맞다() {
        let (snapshot, table) = agy_tables();
        assert_eq!(report(&problems_of(&snapshot, &table, agy_token)), "");
    }

    #[test]
    fn 붙이기로_하고_붙이지_않은_줄이_없다() {
        let mut left = Vec::new();
        let (snapshot, table) = agy_tables();
        for (name, snapshot, table) in [("claude", read("claude-wire.json"), claude_coverage()), ("agy", snapshot, table)] {
            for (group, coverage) in &table {
                let pending = coverage_counts(&items(&snapshot, group), coverage)[&CoverageStatus::Pending];
                if pending > 0 {
                    left.push(format!("{name}.{group}: {pending}"));
                }
            }
        }
        assert!(left.is_empty(), "{left:?}");
    }
}

mod 기준표의_대조 {
    use super::*;

    #[test]
    fn 줄_없는_항목과_조사표에_없는_줄을_짚는다() {
        let group = CoverageGroup {
            rules: vec![rule(r"Get\w+", "묶어 뺀다")],
            ..CoverageGroup::of([each(&["alpha"], wired(LEDGER).token("CoverageRow")), each(&["beta"], excluded("쓰지 않는다"))])
        };
        assert_eq!(
            lines(&check_coverage("g", &names(&["alpha", "gamma", "GetThing"]), &group, &itself)),
            ["gamma: 기준표에 줄이 없습니다", "beta: 조사표에 없는 항목입니다(없어졌으면 줄을 지우고, 실측으로 안 것이면 observed 로 적습니다)"]
        );
    }

    #[test]
    fn 자리에_이름이_없는_wired_와_까닭_없는_제외를_짚는다() {
        let bad = group([
            ("alpha", wired(LEDGER)),
            ("beta", CoverageRow::new(CoverageStatus::Excluded)),
            ("gamma", wired("crates/agent-drivers/src/coverage/없는-파일.rs")),
        ]);
        assert_eq!(
            lines(&check_coverage("g", &names(&["alpha", "beta", "gamma"]), &bad, &itself)),
            [
                "alpha: crates/agent-drivers/src/coverage/ledger.rs 에 「alpha」 이 없습니다",
                "beta: 까닭이 없습니다",
                "gamma: 자리의 파일이 없습니다: crates/agent-drivers/src/coverage/없는-파일.rs",
            ]
        );
    }

    #[test]
    fn 줄과_규칙에_함께_걸리면_짚는다() {
        let twice = CoverageGroup { rules: vec![rule(r"Get\w+", "규칙")], ..group([("GetThing", excluded("줄"))]) };
        assert!(coverage_of(&twice, "GetThing").ambiguous);
        assert_eq!(lines(&check_coverage("g", &names(&["GetThing"]), &twice, &itself)), ["GetThing: 줄이나 규칙 둘 이상에 걸립니다"]);
    }

    #[test]
    fn 앱_몫_줄은_자리를_앱의_기준표에_둔다_앱의_기준표와_어긋나면_짚는다() {
        let shared = group([
            ("alpha", hosted(CoverageStatus::Wired, "앱이 한다")),
            ("beta", hosted(CoverageStatus::Emulated, "앱이 흉내 낸다")),
            ("gamma", excluded("쓰지 않는다")),
        ]);
        assert_eq!(check_coverage("g", &names(&["alpha", "beta", "gamma"]), &shared, &itself), []);
        let placed = group([("alpha", CoverageRow { r#where: Some("server/a.rs".to_owned()), ..hosted(CoverageStatus::Wired, "앱이 한다") })]);
        assert_eq!(lines(&check_coverage("g", &names(&["alpha"]), &placed, &itself)), ["alpha: 앱 몫 줄의 자리는 앱의 기준표에 적습니다"]);
        let own = rows([("alpha", wired(LEDGER).token("CoverageRow")), ("beta", emulated(LEDGER, "앱의 큐"))]);
        assert_eq!(hosted_problems("g", &shared, &own, ROOT, &itself), []);
        let own = rows([("alpha", emulated(LEDGER, "다르다")), ("gamma", emulated(LEDGER, "남는다"))]);
        assert_eq!(
            lines(&hosted_problems("g", &shared, &own, ROOT, &itself)),
            [
                "alpha: 드라이버 줄은 wired 인데 앱의 줄은 emulated 입니다",
                "beta: 앱의 기준표에 줄이 없습니다",
                "gamma: 드라이버 기준표가 앱 몫으로 적지 않은 항목입니다",
            ]
        );
    }
}

mod 선의_조사 {
    use super::*;

    const DECLARATIONS: &str = r"
/** 주석의 { 와 ; 는 세지 않는다 */
declare type SDKControlRequestInner = SDKControlInterruptRequest | SDKControlMcpToggleRequest;
declare type SDKControlInterruptRequest = {
    subtype: 'interrupt';
};
declare type SDKControlMcpToggleRequest = {
    subtype: 'mcp_toggle';
    serverName: string;
};
export declare type SDKMessage = SDKAssistantMessage | SDKResultMessage | SDKStatusMessage;
export declare type SDKAssistantMessage = {
    type: 'assistant';
    message: { content: { type: 'text' }[] };
};
export declare type SDKResultMessage = SDKResultSuccess | SDKResultError;
export declare type SDKResultSuccess = { type: 'result'; subtype: 'success'; };
export declare type SDKResultError = { type: 'result'; subtype: 'error_max_turns' | 'error_during_execution'; };
export declare type SDKStatusMessage = { type: 'system'; subtype: 'status'; };
export declare const HOOK_EVENTS: readonly ['PreToolUse', 'Stop'];
export declare type Options = {
    cwd?: string;
    /** 설명 */
    hooks?: Partial<Record<string, { a: string; }[]>>;
    stderr?: (data: string) => void;
};
export declare function query(_params: { prompt: string; }): void;
export declare async function listSessions(): Promise<void>;
";

    #[test]
    fn sdk_의_타입_선언에서_제어_요청_메시지_훅_옵션_함수를_뽑는다() {
        let census = claude_wire_census(DECLARATIONS);
        assert_eq!(census.requests, ["interrupt", "mcp_toggle"]);
        assert_eq!(census.messages, ["assistant", "result/error_during_execution", "result/error_max_turns", "result/success", "system/status"]);
        assert_eq!(census.hooks, ["PreToolUse", "Stop"]);
        assert_eq!(census.options, ["cwd", "hooks", "stderr"]);
        assert_eq!(census.functions, ["listSessions", "query"]);
    }

    #[test]
    fn 도움말의_줄_머리에_선_플래그만_뽑는다() {
        let help = [
            "  --add-dir <directories...>            More directories",
            "  -c, --continue                        Continue (see --resume)",
            "  --allowedTools, --allowed-tools <tools...>",
            "                                        --debug='!hooks'",
            "Available subcommands:",
        ];
        assert_eq!(help_flags(&help.join("\n")), ["--add-dir", "--allowed-tools", "--allowedTools", "--continue"]);
    }

    fn field(number: u8, body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        [&[(number << 3) | 2, u8::try_from(body.len()).unwrap()], body].concat()
    }

    fn method(name: &str, streaming: bool) -> Vec<u8> {
        let flag: &[u8] = if streaming { &[6 << 3, 1] } else { &[] };
        field(2, [field(1, name), field(2, ".pkg.In"), field(3, ".pkg.Out"), flag.to_vec()].concat())
    }

    #[test]
    fn 실행_파일에_박힌_서술자에서_서비스의_메서드를_읽는다() {
        let descriptor = [
            field(1, "third_party/x/language_server_pb/language_server.proto"),
            field(2, "pkg"),
            field(4, field(1, "In")),
            field(6, [field(1, "OtherService"), method("Ping", false)].concat()),
            field(6, [field(1, "LanguageServerService"), method("StartCascade", false), method("StreamAgentStateUpdates", true)].concat()),
        ]
        .concat();
        let other = [field(1, "other.proto"), field(3, "third_party/x/language_server_pb/language_server.proto")].concat();
        let binary = [&[0, 1, 2, 3], other.as_slice(), &[9, 9], &descriptor, &[0, 0]].concat();
        let file = "language_server_pb/language_server.proto";
        assert_eq!(
            proto_service_methods(&binary, file, "LanguageServerService"),
            [ProtoMethod { name: "StartCascade".to_owned(), streaming: false }, ProtoMethod { name: "StreamAgentStateUpdates".to_owned(), streaming: true },]
        );
        assert_eq!(proto_service_methods(&binary, file, "없는 서비스"), []);
    }

    #[test]
    fn 훅_인자의_이름에서_훅_이벤트를_읽는다_모르는_이름은_그대로_낸다() {
        let binary = b"\x00pre_tool_hook_args\x00stop_hook_args\x01brand_new_hook_args\x00Bad_hook_args";
        assert_eq!(agy_hook_events(binary), ["brand_new_hook_args", "PreToolUse", "Stop"]);
    }

    #[test]
    fn 달라진_항목을_낸다() {
        let diff = census_diff(&names(&["a", "b"]), &names(&["b", "c"]));
        assert_eq!((diff.added, diff.removed), (names(&["c"]), names(&["a"])));
    }
}
