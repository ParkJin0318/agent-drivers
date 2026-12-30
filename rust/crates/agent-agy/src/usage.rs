use std::fs;
use std::path::Path;
use std::rc::Rc;

use agent_core::paths::{basename, join, modified_ms, names_in, read_text};
use agent_core::{RecordPlace, TokenEvent, TokenFeed, TokenLedgerFile, TokenLedgers, each_line_from, token_count};
use agent_protocol::i18n::date_formatter;
use agent_protocol::{LocalTokenUsage, jget, jnum, jstr, parse_json};
use indexmap::IndexSet;
use jskit::intl::{DateOptions, Style};
use jskit::rt::{self, LocalFuture};
use jskit::{Num, Result, json, text, time};
use serde_json::Value;

const PLANNER: &str = "PLANNER_RESPONSE";

fn transcript_path(brain: &str, conversation: &str) -> String {
    join(brain, &[conversation, ".system_generated", "logs", "transcript.jsonl"])
}

pub fn read_agy_monthly_usage(home: &str, now: Option<i64>) -> LocalTokenUsage {
    let today = time::here(now.unwrap_or_else(time::now_ms));
    let month_start = time::from_local(i64::from(today.year()), i64::from(today.month()), 1, 0, 0, 0).unwrap_or_default();
    let mut summary =
        LocalTokenUsage { month_label: date_formatter(&DateOptions { month: Some(Style::Long), ..Default::default() }, month_start), ..Default::default() };
    let brain = join(home, &[".gemini", "antigravity-cli", "brain"]);
    let mut models = IndexSet::new();
    for conversation in names_in(&brain).unwrap_or_default() {
        let transcript = transcript_path(&brain, &conversation);
        let Ok(stats) = fs::metadata(&transcript) else { continue };
        if modified_ms(&stats) < month_start as f64 {
            continue;
        }
        let Ok(content) = read_text(&transcript) else { continue };
        for raw in content.split('\n').filter(|raw| raw.contains(PLANNER)) {
            let Some(line) = parse_json(raw) else { continue };
            if jstr(jget(&line, &["type"])) != Some(PLANNER) {
                continue;
            }
            if jstr(jget(&line, &["created_at"])).and_then(time::parse).is_some_and(|created| created < month_start) {
                continue;
            }
            let count = |key: &str| line.get(key).and_then(Value::as_f64).filter(|count| count.is_finite()).unwrap_or(0.0);
            let (input, cache, output) = (count("input_tokens"), count("cache_read_tokens"), count("output_tokens"));
            if input == 0.0 && cache == 0.0 && output == 0.0 {
                continue;
            }
            summary.input_tokens += input as i64;
            summary.cache_read_tokens += cache as i64;
            summary.output_tokens += output as i64;
            summary.total_tokens += (input + cache + output) as i64;
            summary.turns += 1;
            if let Some(model) = jstr(jget(&line, &["model"])).filter(|model| !model.is_empty()) {
                models.insert(model.to_owned());
            }
        }
    }
    summary.models = models.into_iter().collect();
    summary.models.sort_by(|lhs, rhs| text::compare(lhs, rhs));
    summary
}

pub fn agy_token_event(line: &str, conversation: &str, fallback_at: f64) -> Option<TokenEvent> {
    let line = parse_json(line)?;
    if jstr(jget(&line, &["type"])) != Some(PLANNER) {
        return None;
    }
    let count = |key: &str| token_count(jget(&line, &[key]));
    let (input, cache_read, output) = (count("input_tokens"), count("cache_read_tokens"), count("output_tokens"));
    if input + cache_read + output == 0.0 {
        return None;
    }
    Some(TokenEvent {
        at: jstr(jget(&line, &["created_at"])).and_then(time::parse).unwrap_or(fallback_at as i64),
        model: jstr(jget(&line, &["model"])).filter(|model| !model.is_empty()).unwrap_or("agy").to_owned(),
        project: None,
        key: jnum(jget(&line, &["step_index"])).map(|step| format!("{conversation}:{}", json::stringify(&Num(step)))),
        input,
        cache_read,
        cache_write: 0.0,
        output,
    })
}

struct AgyTokenLedgers {
    root: String,
}

impl TokenLedgers for AgyTokenLedgers {
    fn list(&self) -> Result<Vec<TokenLedgerFile>> {
        Ok(names_in(&self.root)
            .unwrap_or_default()
            .iter()
            .filter_map(|conversation| {
                let path = transcript_path(&self.root, conversation);
                let stats = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
                Some(TokenLedgerFile { path, size: stats.len(), modified_at: modified_ms(&stats) })
            })
            .collect())
    }

    fn read(&self, file: &TokenLedgerFile, from: u64, mut feed: TokenFeed) -> LocalFuture<Result<u64>> {
        let file = file.clone();
        rt::boxed(async move {
            let path = Path::new(&file.path);
            let conversation = path.ancestors().nth(3).map(|folder| basename(&folder.to_string_lossy()).to_owned()).unwrap_or_default();
            each_line_from(path, from, |line| {
                let text = String::from_utf8_lossy(line);
                if text.contains(PLANNER)
                    && let Some(event) = agy_token_event(&text, &conversation, file.modified_at)
                {
                    feed(event);
                }
            })
            .await
        })
    }
}

pub fn agy_token_ledgers(place: &RecordPlace) -> Rc<dyn TokenLedgers> {
    let root = place.root.clone().unwrap_or_else(|| join(&place.home, &[".gemini", "antigravity-cli", "brain"]));
    Rc::new(AgyTokenLedgers { root })
}
