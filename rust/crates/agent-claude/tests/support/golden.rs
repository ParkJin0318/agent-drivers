#![allow(dead_code)]

use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use agent_claude::project_directory_name;
use agent_core::ForkPoint;
use agent_protocol::JsonObject;
use serde::Serialize;
use serde_json::Value;
use tempfile::TempDir;

pub fn golden(name: &str) -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(format!("{name}.json"));
    let cases = jskit::json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    cases.as_array().unwrap().clone()
}

pub fn plain(value: impl Serialize) -> Value {
    jskit::json::parse(&jskit::json::stringify(&serde_json::to_value(value).unwrap())).unwrap()
}

pub fn object(value: &Value) -> &JsonObject {
    value.as_object().unwrap()
}

pub fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_else(|| panic!("{key} 가 글이 아니다: {value}"))
}

#[derive(Default)]
pub struct Wrong {
    pub count: usize,
    shown: Vec<String>,
}

impl Wrong {
    pub fn check(&mut self, name: impl std::fmt::Display, got: impl Serialize, wanted: Option<&Value>) {
        let got = plain(got);
        let wanted = plain(wanted.unwrap_or(&Value::Null));
        if got != wanted {
            self.count += 1;
            if self.shown.len() < 12 {
                self.shown.push(format!("[{name}]\n  받음 {got}\n  바람 {wanted}"));
            }
        }
    }

    pub fn exact(&mut self, name: impl std::fmt::Display, got: impl Serialize, wanted: Option<&Value>) {
        let texts = [plain(got), plain(wanted)].map(|value| jskit::json::stringify(&value));
        let [got, wanted] = texts.map(Value::String);
        self.check(name, got, Some(&wanted));
    }

    #[track_caller]
    pub fn done(self) {
        assert!(self.count == 0, "{}개가 다르다\n{}", self.count, self.shown.join("\n"));
    }
}

pub struct Folder {
    _folder: TempDir,
    pub root: String,
}

impl Folder {
    pub fn new(files: &Value) -> Self {
        let folder = tempfile::Builder::new().prefix("claude-golden-").tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap().to_str().unwrap().to_owned();
        let made = Folder { _folder: folder, root };
        for file in files.as_array().into_iter().flatten() {
            made.plant(file);
        }
        made
    }

    pub fn place(&self, text: &str) -> String {
        let text = text.replace("ROOT", &self.root);
        let Some((before, rest)) = text.split_once("{project:") else { return text };
        let (cwd, after) = rest.split_once('}').unwrap();
        format!("{before}{}{after}", project_directory_name(cwd))
    }

    fn plant(&self, file: &Value) {
        let path = PathBuf::from(self.place(&format!("ROOT/{}", string(file, "path"))));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if let Some(link) = file.get("link") {
            return symlink(self.place(link.as_str().unwrap()), path).unwrap();
        }
        if file.get("directory").is_some() {
            fs::create_dir_all(&path).unwrap();
        } else {
            fs::write(&path, self.bytes(&file["parts"])).unwrap();
        }
        if let Some(at) = file.get("at").and_then(Value::as_f64) {
            File::open(&path).unwrap().set_modified(UNIX_EPOCH + Duration::from_micros((at * 1000.0) as u64)).unwrap();
        }
    }

    fn bytes(&self, parts: &Value) -> Vec<u8> {
        let part = |part: &Value| match part {
            Value::String(text) => self.place(text).into_bytes(),
            _ => match part.get("bytes") {
                Some(bytes) => bytes.as_array().unwrap().iter().map(|byte| byte.as_u64().unwrap() as u8).collect(),
                None => string(part, "repeat").repeat(part["times"].as_u64().unwrap() as usize).into_bytes(),
            },
        };
        parts.as_array().into_iter().flatten().flat_map(part).collect()
    }

    pub fn hide(&self, value: impl Serialize) -> Value {
        let text = serde_json::to_string(&value).unwrap();
        serde_json::from_str(&text.replace(&self.root, "ROOT").replace(&project_directory_name(&self.root), "PROJECT")).unwrap()
    }
}

pub fn point(value: &Value) -> ForkPoint {
    if let Some(turn) = value.get("turn") {
        return ForkPoint::Turn(turn.as_i64().unwrap());
    }
    match value.get("cursor") {
        Some(cursor) => ForkPoint::Cursor(cursor.as_str().unwrap().to_owned()),
        None => ForkPoint::Message(string(value, "message").to_owned()),
    }
}
