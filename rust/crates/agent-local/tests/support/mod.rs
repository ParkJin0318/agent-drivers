#![allow(dead_code)]

pub mod fake_openai;

use std::sync::Once;

use serde_json::Value;

/// The golden values were recorded in Seoul; call before anything reads the local time.
pub fn seoul() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe { std::env::set_var("TZ", "Asia/Seoul") });
}

pub fn golden(name: &str) -> Value {
    seoul();
    let path = format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"))).unwrap()
}

pub fn plant(root: &std::path::Path, files: &Value) {
    use std::os::unix::fs::PermissionsExt;
    for (name, content) in files.as_object().into_iter().flatten() {
        let (path, content) = (root.join(name), content.as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        if content.starts_with("#!") {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

pub fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(|entry| entry.as_str().unwrap().to_owned()).collect()
}
