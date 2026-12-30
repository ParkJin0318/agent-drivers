use std::path::{Path, PathBuf};
use std::rc::Rc;

use agent_core::paths::modified_ms;
use agent_core::{RecordPlace, TokenEvent, TokenFeed, TokenLedgerFile, TokenLedgers, each_line_from, token_count};
use agent_protocol::{jget, jstr, jstring, parse_json};
use futures::FutureExt;
use jskit::rt::LocalFuture;
use jskit::{Result, time};

use crate::transcript::projects_root_in;

const USAGE_MARK: &[u8] = br#""usage":{"#;
const ASSISTANT_MARK: &[u8] = br#""type":"assistant""#;
const SYNTHETIC_MODEL: &str = "<synthetic>";

pub fn claude_token_event(line: &str) -> Option<TokenEvent> {
    let json = parse_json(line)?;
    if jstr(jget(&json, &["type"])) != Some("assistant") {
        return None;
    }
    let message = jget(&json, &["message"]);
    let model = jstring(jget(message, &["model"])).filter(|model| !model.is_empty() && model != SYNTHETIC_MODEL)?;
    let count = |key: &str| token_count(jget(message, &["usage", key]));
    let (input, cache_read) = (count("input_tokens"), count("cache_read_input_tokens"));
    let (cache_write, output) = (count("cache_creation_input_tokens"), count("output_tokens"));
    if input + cache_read + cache_write + output == 0.0 {
        return None;
    }
    let at = time::parse(jstr(jget(&json, &["timestamp"]))?)?;
    let id = jstr(jget(message, &["id"])).filter(|id| !id.is_empty());
    let request = jstr(jget(&json, &["requestId"])).unwrap_or("");
    Some(TokenEvent {
        at,
        model,
        project: jstring(jget(&json, &["cwd"])).filter(|cwd| !cwd.is_empty()),
        key: id.map(|id| format!("{id}:{request}")),
        input,
        cache_read,
        cache_write,
        output,
    })
}

pub(crate) fn names(directory: &Path) -> Vec<String> {
    let Ok(listed) = std::fs::read_dir(directory) else { return Vec::new() };
    listed.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| !name.starts_with('.')).collect()
}

fn contains(line: &[u8], mark: &[u8]) -> bool {
    line.windows(mark.len()).any(|window| window == mark)
}

struct ClaudeTokenLedgers {
    root: PathBuf,
}

pub fn claude_token_ledgers(options: &RecordPlace) -> Rc<dyn TokenLedgers> {
    Rc::new(ClaudeTokenLedgers { root: projects_root_in(options.root.as_ref(), &options.home) })
}

impl TokenLedgers for ClaudeTokenLedgers {
    fn list(&self) -> Result<Vec<TokenLedgerFile>> {
        let mut files = Vec::new();
        let mut add = |path: PathBuf| {
            if let Some(stats) = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file) {
                files.push(TokenLedgerFile { path: path.to_string_lossy().into_owned(), size: stats.len(), modified_at: modified_ms(&stats) });
            }
        };
        for project in names(&self.root) {
            let project = self.root.join(project);
            for name in names(&project) {
                if name.ends_with(".jsonl") {
                    add(project.join(name));
                    continue;
                }
                let subagents = project.join(name).join("subagents");
                for child in names(&subagents).into_iter().filter(|child| child.ends_with(".jsonl")) {
                    add(subagents.join(child));
                }
            }
        }
        Ok(files)
    }

    fn read(&self, file: &TokenLedgerFile, from: u64, mut feed: TokenFeed) -> LocalFuture<Result<u64>> {
        let path = PathBuf::from(&file.path);
        async move {
            each_line_from(&path, from, |line| {
                if contains(line, USAGE_MARK)
                    && contains(line, ASSISTANT_MARK)
                    && let Some(event) = claude_token_event(&String::from_utf8_lossy(line))
                {
                    feed(event);
                }
            })
            .await
        }
        .boxed_local()
    }
}
