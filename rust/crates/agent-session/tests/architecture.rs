use std::fs;
use std::path::{Component, Path, PathBuf};

use agent_protocol::AgentKind;
use jskit::re;
use jskit::regex::RegexExt;

const DRIVERS: [&str; 3] = ["agent-claude", "agent-agy", "agent-local"];
const FACADE: &str = "agent-drivers";
const LABELS: &str = "agent-protocol/src/update.rs";
const CORE: &str = "agent-session/src/agent_session.rs";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn crates_folder() -> PathBuf {
    workspace().join("crates")
}

fn crate_names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(crates_folder())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().join("Cargo.toml").exists())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn section(manifest: &Path, heading: &str) -> Vec<String> {
    let text = fs::read_to_string(manifest).unwrap();
    text.lines()
        .skip_while(|line| line.trim() != heading)
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

fn entry_name(line: &str) -> &str {
    line.split(['.', ' ', '=']).next().unwrap()
}

fn dependency_lines(name: &str) -> Vec<String> {
    section(&crates_folder().join(name).join("Cargo.toml"), "[dependencies]")
}

fn dependencies(name: &str) -> Vec<String> {
    dependency_lines(name).iter().map(|line| entry_name(line).to_string()).collect()
}

fn is_shared(name: &str) -> bool {
    !DRIVERS.contains(&name)
}

fn files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
    let mut found: Vec<PathBuf> = entries
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() { files(&path) } else { vec![path] }
        })
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .collect();
    found.sort();
    found
}

fn short(path: &Path) -> String {
    path.strip_prefix(crates_folder()).unwrap().to_string_lossy().into_owned()
}

fn code(of: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    crate_names()
        .iter()
        .filter(|name| of(name))
        .flat_map(|name| files(&crates_folder().join(name).join("src")))
        .filter(|path| !path.components().any(|part| part.as_os_str() == "testing"))
        .collect()
}

fn offending(paths: &[PathBuf], broken: impl Fn(&str) -> bool) -> Vec<String> {
    paths
        .iter()
        .flat_map(|path| {
            let text = fs::read_to_string(path).unwrap();
            text.lines()
                .enumerate()
                .filter(|(_, line)| !line.trim_start().starts_with("//") && broken(line))
                .map(|(index, _)| format!("{}:{}", short(path), index + 1))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn normalized(path: &Path) -> PathBuf {
    path.components().fold(PathBuf::new(), |mut whole, part| {
        if part == Component::ParentDir {
            whole.pop();
        } else {
            whole.push(part);
        }
        whole
    })
}

fn files_from_outside(folders: &[&str], boundary: impl Fn(&Path) -> PathBuf) -> Vec<String> {
    let included = re!(r#"(?:include_str!|include_bytes!|include!)\(\s*"([^"]+)"|#\[path\s*=\s*"([^"]+)""#);
    let mut offenders = Vec::new();
    for name in crate_names() {
        let root = crates_folder().join(&name);
        let inside = boundary(&root);
        for path in folders.iter().flat_map(|folder| files(&root.join(folder))) {
            for found in included.captures_iter(&fs::read_to_string(&path).unwrap()) {
                let found = found.unwrap();
                let target = found.get(1).or(found.get(2)).unwrap().as_str().to_string();
                if !normalized(&path.parent().unwrap().join(&target)).starts_with(&inside) {
                    offenders.push(format!("{} → {target}", short(&path)));
                }
            }
        }
    }
    offenders
}

#[test]
fn 크레이트의_소스는_제_폴더_밖의_파일을_담지_않는다() {
    assert_eq!(files_from_outside(&["src"], Path::to_path_buf), [] as [String; 0]);
}

#[test]
fn 드라이버는_이_패키지_밖의_파일을_상대_경로로_가져오지_않는다() {
    let package = workspace().parent().unwrap().to_path_buf();
    let mut offenders = files_from_outside(&["src", "tests"], |_| package.clone());
    for line in section(&workspace().join("Cargo.toml"), "[workspace.dependencies]") {
        if line.contains("path =") && !line.contains(&format!("path = \"crates/{}\"", entry_name(&line))) {
            offenders.push(line);
        }
    }
    assert_eq!(offenders, [] as [String; 0]);
}

#[test]
fn 크레이트의_의존은_모두_작업_공간의_표에서_온다() {
    let table: Vec<String> = section(&workspace().join("Cargo.toml"), "[workspace.dependencies]").iter().map(|line| entry_name(line).to_string()).collect();
    let offenders: Vec<String> = crate_names()
        .iter()
        .flat_map(|name| {
            let table = &table;
            dependency_lines(name)
                .into_iter()
                .filter(move |line| !table.iter().any(|known| known == entry_name(line)) || !line.contains("workspace = true"))
                .map(move |line| format!("{name} → {line}"))
        })
        .collect();
    assert_eq!(offenders, [] as [String; 0]);
}

#[test]
fn 드라이버는_에이전트_sdk_를_가져오지_않고_claude_p_를_띄우지_않는다() {
    let everything = code(|_| true);
    assert_eq!(offending(&everything, |line| line.contains("claude-agent-sdk") || line.contains("claude_agent_sdk")), [] as [String; 0]);
    assert_eq!(offending(&code(|name| name == "agent-claude"), |line| re!(r#""-p"|"--print""#).test(line)), [] as [String; 0]);
    assert_eq!(offending(&everything, |line| line.contains("claude") && re!(r#""-p"|"--print""#).test(line)), [] as [String; 0]);
}

#[test]
fn 에이전트의_드라이버는_서로를_의존하지_않는다() {
    for name in DRIVERS {
        let crossed: Vec<String> = dependencies(name).into_iter().filter(|dependency| DRIVERS.contains(&dependency.as_str())).collect();
        assert_eq!(crossed, [] as [String; 0], "{name}");
    }
}

#[test]
fn 에이전트의_통신은_그_에이전트의_크레이트_밖으로_나오지_않는다_파사드만_드라이버를_의존한다() {
    let mut offenders = Vec::new();
    for name in crate_names().into_iter().filter(|name| is_shared(name) && name != FACADE) {
        for line in dependency_lines(&name) {
            if DRIVERS.contains(&entry_name(&line)) && !(name == "agent-session" && line.contains("optional = true")) {
                offenders.push(format!("{name} → {line}"));
            }
        }
    }
    assert_eq!(offenders, [] as [String; 0]);
    assert_eq!(section(&crates_folder().join("agent-session/Cargo.toml"), "[features]"), [r#"testing = ["dep:agent-agy"]"#]);
    let names_a_driver = |line: &str| re!(r"\bagent_(?:claude|agy|local)::").test(line);
    assert_eq!(offending(&code(|name| is_shared(name) && name != FACADE), names_a_driver), [] as [String; 0]);
}

#[test]
fn 드라이버와_밑의_크레이트는_세션의_코어를_의존하지_않는다() {
    for name in crate_names().iter().filter(|name| !["agent-session", FACADE].contains(&name.as_str())) {
        let raised: Vec<String> = dependencies(name).into_iter().filter(|dependency| ["agent-session", FACADE].contains(&dependency.as_str())).collect();
        assert_eq!(raised, [] as [String; 0], "{name}");
    }
}

#[test]
fn 에이전트_크레이트_밖의_코드는_에이전트를_이름으로_가르지_않는다() {
    let shared = code(is_shared);
    let compared = |line: &str| {
        re!(r"[!=]=\s*&?(?:Some\()?AgentKind::(?:Claude|Agy|Local)\b|\bAgentKind::(?:Claude|Agy|Local)\)?\s*[!=]=|matches!\(.*\bAgentKind::(?:Claude|Agy|Local)\b").test(line)
    };
    assert_eq!(offending(&shared, compared), [] as [String; 0]);
    let arms = offending(&shared, |line| re!(r"\bAgentKind::(?:Claude|Agy|Local)\b[^=]*=>").test(line));
    assert_eq!(arms.len(), AgentKind::ALL.len(), "{arms:?}");
    assert!(arms.iter().all(|at| at.starts_with(LABELS)), "{arms:?}");
}

#[test]
fn 에이전트의_연결은_세션의_코어만_짓는다_다른_코드는_정의의_connect_를_부르지_않는다() {
    let connects = |text: &str| re!(r"\.connect\(\s*(?:&?[\w.]*[sS]pec\b|[^)]*\bSessionOpen::)").test(text);
    let owner = crates_folder().join(CORE);
    let others: Vec<PathBuf> = code(|_| true).into_iter().filter(|path| *path != owner).collect();
    let offenders: Vec<String> = others.iter().filter(|path| connects(&fs::read_to_string(path).unwrap())).map(|path| short(path)).collect();
    assert_eq!(offenders, [] as [String; 0]);
    assert!(connects(&fs::read_to_string(owner).unwrap()));
}

#[test]
fn 에이전트_크레이트_밖의_코드는_런의_결과_봉투를_짓지도_풀지도_않는다() {
    assert_eq!(offending(&code(is_shared), |line| re!(r#""is_error"|\bstructured_output\b"#).test(line)), [] as [String; 0]);
}

#[test]
fn 에이전트_크레이트_밖의_코드는_한_에이전트의_도구_이름과_입력의_칸_이름을_모른다() {
    let words = |line: &str| {
        re!(r"\b(?:invoke_subagent|run_command|send_command_input|browser_subagent|subagent_type|CommandLine|AbsolutePath|TargetFile|SearchPath|toolSummary)\b")
            .test(line)
    };
    assert_eq!(offending(&code(is_shared), words), [] as [String; 0]);
}
