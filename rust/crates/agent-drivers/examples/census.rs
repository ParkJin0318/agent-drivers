use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::run_quick;
use agent_drivers::Env;
use agent_drivers::coverage::{agy_wire_census, census_diff, claude_wire_census, help_flags};
use jskit::{Result, bail, json, re, rt};
use serde_json::{Map, Value, json};

const COVERAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../agent-session/coverage");
const TIMEOUT_MS: u64 = 30_000;

struct Options {
    write: bool,
    sdk_types: Option<String>,
    only: Option<String>,
}

fn options(args: &[String]) -> Options {
    Options {
        write: args.iter().any(|arg| arg == "--write"),
        sdk_types: args.iter().position(|arg| arg == "--sdk-types").and_then(|at| args.get(at + 1).cloned()),
        only: args.iter().find(|arg| *arg == "claude" || *arg == "agy").cloned(),
    }
}

fn which(name: &str) -> Option<String> {
    let runs = |path: &PathBuf| path.metadata().is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0);
    env::split_paths(&env::var_os("PATH")?).map(|folder| folder.join(name)).find(runs).map(|path| path.to_string_lossy().into_owned())
}

async fn output(executable: &str, args: &[&str]) -> Result<String> {
    let environment: Env = env::vars_os().map(|(name, value)| (name.to_string_lossy().into_owned(), value.to_string_lossy().into_owned())).collect();
    let cwd = env::current_dir()?;
    let result = run_quick(executable, args, &cwd.to_string_lossy(), &environment, TIMEOUT_MS).await?;
    Ok(format!("{}\n{}", result.stdout, result.stderr))
}

fn version(text: &str) -> String {
    re!(r"[0-9]+\.[0-9]+\.[0-9]+").find(text).ok().flatten().map_or_else(|| "unknown".to_owned(), |found| found.as_str().to_owned())
}

struct SdkTypes {
    text: String,
    version: String,
}

fn manifest_version(manifest: &Path) -> Result<String> {
    let manifest: Value = serde_json::from_str(&fs::read_to_string(manifest)?)?;
    Ok(manifest.get("version").map_or_else(|| "unknown".to_owned(), json::display))
}

async fn sdk_types(given: Option<&str>) -> Result<SdkTypes> {
    if let Some(types) = given {
        let manifest = Path::new(types).with_file_name("package.json");
        let version = if manifest.exists() { manifest_version(&manifest)? } else { "unknown".to_owned() };
        return Ok(SdkTypes { text: fs::read_to_string(types)?, version });
    }
    let folder = tempfile::Builder::new().prefix("agent-census-").tempdir()?;
    let directory = folder.path().to_string_lossy();
    output("npm", &["pack", "@anthropic-ai/claude-agent-sdk", "--pack-destination", &directory, "--silent"]).await?;
    let tarball = fs::read_dir(folder.path())?.flatten().map(|entry| entry.path()).find(|path| path.extension().is_some_and(|kind| kind == "tgz"));
    let Some(tarball) = tarball else {
        bail!("Agent SDK 꾸러미를 받지 못했습니다. --sdk-types <sdk.d.ts> 로 주십시오.");
    };
    output("tar", &["-xzf", &tarball.to_string_lossy(), "-C", &directory, "package/sdk.d.ts", "package/package.json"]).await?;
    let package = folder.path().join("package");
    Ok(SdkTypes { text: fs::read_to_string(package.join("sdk.d.ts"))?, version: manifest_version(&package.join("package.json"))? })
}

fn strings(value: Option<&Value>) -> Vec<String> {
    let items = value.and_then(Value::as_array).into_iter().flatten();
    items.filter_map(|item| item.as_str().map(str::to_owned)).collect()
}

fn settle(file: &str, next: &Map<String, Value>, write: bool) -> Result<bool> {
    let path = Path::new(COVERAGE).join(file);
    let previous: Option<Value> = if path.exists() { Some(serde_json::from_str(&fs::read_to_string(&path)?)?) } else { None };
    let source = next["source"].as_object().into_iter().flatten();
    println!("\n# {file} — {}", source.map(|(key, value)| format!("{key} {}", json::display(value))).collect::<Vec<_>>().join(" · "));
    let mut changed = previous.is_none();
    for (group, items) in next.iter().filter(|(_, items)| items.is_array()) {
        let items = strings(Some(items));
        let diff = census_diff(&strings(previous.as_ref().and_then(|previous| previous.get(group))), &items);
        let same = diff.added.is_empty() && diff.removed.is_empty();
        let counts = if same { String::new() } else { format!(" (+{} −{})", diff.added.len(), diff.removed.len()) };
        println!("{group}: {}개{counts}", items.len());
        diff.added.iter().for_each(|item| println!("  + {item}"));
        diff.removed.iter().for_each(|item| println!("  − {item}"));
        changed |= !same;
    }
    if let Some(previous) = &previous {
        changed |= previous.get("source").map(json::stringify) != next.get("source").map(json::stringify);
    }
    if write {
        fs::write(path, format!("{}\n", json::pretty(next)))?;
    }
    Ok(changed)
}

fn snapshot(source: Value, census: impl serde::Serialize, more: Value) -> Map<String, Value> {
    let parts = [json!({ "source": source }), json::to_value(census), more];
    parts.into_iter().filter_map(|part| if let Value::Object(part) = part { Some(part) } else { None }).flatten().collect()
}

async fn census(options: Options) -> Result<u8> {
    let mut changed = false;
    if options.only.as_deref() != Some("agy") {
        let types = sdk_types(options.sdk_types.as_deref()).await?;
        let (cli, flags) = match which("claude") {
            Some(claude) => (version(&output(&claude, &["--version"]).await?), help_flags(&output(&claude, &["--help"]).await?)),
            None => ("unknown".to_owned(), Vec::new()),
        };
        let next = snapshot(json!({ "sdk": types.version, "cli": cli }), claude_wire_census(&types.text), json!({ "flags": flags }));
        changed |= settle("claude-wire.json", &next, options.write)?;
    }
    if options.only.as_deref() != Some("claude") {
        let Some(agy) = which("agy") else {
            eprintln!("agy 를 찾지 못했습니다.");
            return Ok(2);
        };
        let found = agy_wire_census(&fs::read(fs::canonicalize(&agy)?)?);
        if found.rpc.is_empty() {
            eprintln!(
                "agy 의 실행 파일에서 language server 의 서술자를 찾지 못했습니다 — 박힌 꼴이 바뀌었습니다(`crates/agent-drivers/src/coverage/census.rs`)."
            );
            return Ok(2);
        }
        let source = json!({ "cli": version(&output(&agy, &["--version"]).await?) });
        let flags = json!({
            "flags": help_flags(&output(&agy, &["--help"]).await?),
            "stdioFlags": help_flags(&output(&agy, &["acp", "--help"]).await?),
        });
        changed |= settle("agy-wire.json", &snapshot(source.clone(), json!({ "hooks": found.hooks }), flags), options.write)?;
        changed |= settle("agy-rpc.local.json", &snapshot(source, json!({ "rpc": found.rpc }), json!({})), options.write)?;
    }
    if changed && !options.write {
        println!("\n조사표와 다릅니다. `--write` 로 조사표를 갱신하고 기준표(`crates/agent-drivers/src/coverage/claude.rs`·`agy.rs`)의 줄을 채우십시오.");
        return Ok(1);
    }
    println!("{}", if options.write { "\n조사표를 썼습니다." } else { "\n조사표와 같습니다." });
    Ok(0)
}

fn main() -> Result<ExitCode> {
    let args: Vec<String> = env::args().skip(1).collect();
    rt::run(census(options(&args))).map(ExitCode::from)
}
