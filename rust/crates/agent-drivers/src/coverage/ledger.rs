use std::collections::HashMap;
use std::path::PathBuf;

use indexmap::{IndexMap, IndexSet};
use jskit::regex;
use serde::{Deserialize, Serialize};

jskit::string_enum! {
    pub enum CoverageStatus {
        Wired = "wired",
        Emulated = "emulated",
        Excluded = "excluded",
        Pending = "pending",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CoverageToken {
    Text(String),
    Checked(bool),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageRow {
    pub status: CoverageStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#where: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<CoverageToken>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted: Option<bool>,
}

impl CoverageRow {
    pub fn new(status: CoverageStatus) -> Self {
        CoverageRow { status, r#where: None, note: None, token: None, observed: None, hosted: None }
    }

    pub fn note(self, note: &str) -> Self {
        CoverageRow { note: Some(note.to_owned()), ..self }
    }

    pub fn token(self, token: &str) -> Self {
        CoverageRow { token: Some(CoverageToken::Text(token.to_owned())), ..self }
    }

    pub fn without_token(self) -> Self {
        CoverageRow { token: Some(CoverageToken::Checked(false)), ..self }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverageRule {
    pub pattern: String,
    pub row: CoverageRow,
}

pub type CoverageRows = IndexMap<String, CoverageRow>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CoverageGroup {
    pub rows: CoverageRows,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<CoverageRule>,
}

impl CoverageGroup {
    pub fn of(rows: impl IntoIterator<Item = CoverageRows>) -> Self {
        CoverageGroup { rows: rows.into_iter().flatten().collect(), rules: Vec::new() }
    }
}

pub fn wired(r#where: &str) -> CoverageRow {
    CoverageRow { r#where: Some(r#where.to_owned()), ..CoverageRow::new(CoverageStatus::Wired) }
}

pub fn emulated(r#where: &str, note: &str) -> CoverageRow {
    CoverageRow { r#where: Some(r#where.to_owned()), ..CoverageRow::new(CoverageStatus::Emulated).note(note) }
}

pub fn excluded(note: &str) -> CoverageRow {
    CoverageRow::new(CoverageStatus::Excluded).note(note)
}

pub fn pending(note: &str) -> CoverageRow {
    CoverageRow::new(CoverageStatus::Pending).note(note)
}

pub fn observed(row: CoverageRow) -> CoverageRow {
    CoverageRow { observed: Some(true), ..row }
}

pub fn hosted(status: CoverageStatus, note: &str) -> CoverageRow {
    CoverageRow { hosted: Some(true), ..CoverageRow::new(status).note(note) }
}

pub fn each(names: &[&str], row: CoverageRow) -> CoverageRows {
    names.iter().map(|name| ((*name).to_owned(), row.clone())).collect()
}

pub struct Covered<'a> {
    pub row: Option<&'a CoverageRow>,
    pub ambiguous: bool,
}

pub fn coverage_of<'a>(group: &'a CoverageGroup, item: &str) -> Covered<'a> {
    let matched: Vec<&CoverageRule> =
        group.rules.iter().filter(|rule| regex::js(&format!("^(?:{})$", rule.pattern), "").is_match(item).unwrap_or(false)).collect();
    match group.rows.get(item) {
        Some(row) => Covered { row: Some(row), ambiguous: !matched.is_empty() },
        None => Covered { row: matched.first().map(|rule| &rule.row), ambiguous: matched.len() > 1 },
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageProblem {
    pub group: String,
    pub item: String,
    pub problem: String,
}

const DRIVERS_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

struct Check<'a> {
    name: &'a str,
    root: PathBuf,
    files: HashMap<String, Option<String>>,
    token_of: &'a dyn Fn(&str) -> String,
    problems: Vec<CoverageProblem>,
}

impl<'a> Check<'a> {
    fn new(name: &'a str, root: &str, token_of: &'a dyn Fn(&str) -> String) -> Self {
        Check { name, root: PathBuf::from(root), files: HashMap::new(), token_of, problems: Vec::new() }
    }

    fn fault(&mut self, item: &str, problem: impl Into<String>) {
        self.problems.push(CoverageProblem { group: self.name.to_owned(), item: item.to_owned(), problem: problem.into() });
    }

    fn note(&mut self, item: &str, row: &CoverageRow) {
        let needs_note = matches!(row.status, CoverageStatus::Excluded | CoverageStatus::Emulated) || row.hosted == Some(true);
        if needs_note && row.note.as_deref().is_none_or(|note| note.trim().is_empty()) {
            self.fault(item, "까닭이 없습니다");
        }
    }

    fn place(&mut self, item: &str, row: &CoverageRow) {
        if !matches!(row.status, CoverageStatus::Wired | CoverageStatus::Emulated) {
            return;
        }
        let Some(place) = &row.r#where else { return self.fault(item, "자리가 없습니다") };
        let path = self.root.join(place);
        let text = self.files.entry(place.clone()).or_insert_with(|| std::fs::read_to_string(path).ok());
        let Some(text) = text else { return self.fault(item, format!("자리의 파일이 없습니다: {place}")) };
        if row.status != CoverageStatus::Wired {
            return;
        }
        let token = match &row.token {
            Some(CoverageToken::Checked(false)) => return,
            Some(CoverageToken::Text(token)) => token.clone(),
            Some(CoverageToken::Checked(true)) | None => (self.token_of)(item),
        };
        if !text.contains(&token) {
            self.fault(item, format!("{place} 에 「{token}」 이 없습니다"));
        }
    }

    fn verify(&mut self, item: &str, row: &CoverageRow) {
        self.note(item, row);
        if row.hosted != Some(true) {
            self.place(item, row);
        } else if row.r#where.is_some() {
            self.fault(item, "앱 몫 줄의 자리는 앱의 기준표에 적습니다");
        }
    }
}

pub fn check_coverage(name: &str, items: &[String], group: &CoverageGroup, token_of: &dyn Fn(&str) -> String) -> Vec<CoverageProblem> {
    let known: IndexSet<&str> = items.iter().map(String::as_str).collect();
    let mut check = Check::new(name, DRIVERS_ROOT, token_of);
    for item in items {
        match coverage_of(group, item) {
            Covered { row: None, .. } => check.fault(item, "기준표에 줄이 없습니다"),
            Covered { ambiguous: true, .. } => check.fault(item, "줄이나 규칙 둘 이상에 걸립니다"),
            Covered { row: Some(row), .. } => check.verify(item, row),
        }
    }
    for (item, row) in group.rows.iter().filter(|(item, _)| !known.contains(item.as_str())) {
        if row.observed == Some(true) {
            check.verify(item, row);
        } else {
            check.fault(item, "조사표에 없는 항목입니다(없어졌으면 줄을 지우고, 실측으로 안 것이면 observed 로 적습니다)");
        }
    }
    check.problems
}

pub fn hosted_problems(name: &str, group: &CoverageGroup, host: &CoverageRows, host_root: &str, token_of: &dyn Fn(&str) -> String) -> Vec<CoverageProblem> {
    let rules = group.rules.iter().map(|rule| (&rule.pattern, &rule.row));
    let hosted_rows: IndexMap<&String, &CoverageRow> = group.rows.iter().chain(rules).filter(|(_, row)| row.hosted == Some(true)).collect();
    let mut check = Check::new(name, host_root, token_of);
    for (item, row) in &hosted_rows {
        let Some(own) = host.get(*item) else {
            check.fault(item, "앱의 기준표에 줄이 없습니다");
            continue;
        };
        if own.status != row.status {
            check.fault(item, format!("드라이버 줄은 {} 인데 앱의 줄은 {} 입니다", row.status.as_str(), own.status.as_str()));
        }
        check.note(item, own);
        check.place(item, own);
    }
    for item in host.keys().filter(|item| !hosted_rows.contains_key(item)) {
        check.fault(item, "드라이버 기준표가 앱 몫으로 적지 않은 항목입니다");
    }
    check.problems
}

pub fn coverage_counts(items: &[String], group: &CoverageGroup) -> IndexMap<CoverageStatus, usize> {
    let mut counts: IndexMap<CoverageStatus, usize> = CoverageStatus::ALL.iter().map(|status| (*status, 0)).collect();
    let all: IndexSet<&String> = items.iter().chain(group.rows.keys()).collect();
    for row in all.into_iter().filter_map(|item| coverage_of(group, item).row) {
        counts[&row.status] += 1;
    }
    counts
}
