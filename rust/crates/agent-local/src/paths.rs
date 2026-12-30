use std::io;
use std::os::unix::fs::PermissionsExt;

pub(crate) fn failure_text(error: &io::Error, action: &str, path: &str) -> String {
    let reason = match error.raw_os_error() {
        Some(libc::ENOENT) => "ENOENT: no such file or directory",
        Some(libc::EACCES) => "EACCES: permission denied",
        Some(libc::EPERM) => "EPERM: operation not permitted",
        Some(libc::EEXIST) => "EEXIST: file already exists",
        Some(libc::ENOTDIR) => "ENOTDIR: not a directory",
        Some(libc::EISDIR) => "EISDIR: illegal operation on a directory",
        Some(libc::EROFS) => "EROFS: read-only file system",
        Some(libc::ENOSPC) => "ENOSPC: no space left on device",
        Some(libc::ENAMETOOLONG) => "ENAMETOOLONG: name too long",
        Some(libc::ELOOP) => "ELOOP: too many symbolic links encountered",
        Some(libc::EMFILE) => "EMFILE: too many open files",
        _ => return format!("{error}, {action} '{path}'"),
    };
    format!("{reason}, {action} '{path}'")
}

pub(crate) fn which(name: &str, search: &str) -> Option<String> {
    let runs = |path: &str| std::fs::metadata(path).is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0);
    if name.contains('/') {
        return runs(name).then(|| name.to_owned());
    }
    search.split(':').filter(|directory| !directory.is_empty()).map(|directory| format!("{}/{name}", directory.trim_end_matches('/'))).find(|path| runs(path))
}

fn normal_parts(path: &str, absolute: bool) -> Vec<&str> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            _ => parts.push(part),
        }
    }
    parts
}

pub(crate) fn normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let joined = normal_parts(path, absolute).join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

pub(crate) fn join(base: &str, path: &str) -> String {
    normalize(&format!("{base}/{path}"))
}

pub(crate) fn basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
}

pub(crate) fn absolute(path: &str, cwd: &str) -> String {
    let expanded = match path.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None => path.to_owned(),
    };
    if expanded.starts_with('/') { expanded } else { join(cwd, &expanded) }
}

pub(crate) fn shown(path: &str, cwd: &str) -> String {
    let (from, to) = (normal_parts(cwd, true), normal_parts(path, true));
    if to.len() > from.len() && to.starts_with(&from) && !to[from.len()].starts_with("..") { to[from.len()..].join("/") } else { path.to_owned() }
}
