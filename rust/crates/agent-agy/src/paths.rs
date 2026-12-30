pub(crate) fn remove_all(path: &str) -> std::io::Result<()> {
    let removed =
        std::fs::symlink_metadata(path).and_then(|metadata| if metadata.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) });
    match removed {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

pub(crate) fn home_dir(env: &agent_core::Env) -> String {
    env.get("HOME")
        .filter(|home| !home.is_empty())
        .cloned()
        .or_else(|| std::env::home_dir().map(|home| home.to_string_lossy().into_owned()))
        .unwrap_or_default()
}
