use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;

fn normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut kept: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if kept.last().is_some_and(|last| *last != "..") => {
                kept.pop();
            }
            ".." if absolute => {}
            _ => kept.push(part),
        }
    }
    let joined = kept.join("/");
    let last = if path.ends_with('/') && !(absolute && joined.is_empty()) { "/" } else { "" };
    match (absolute, joined.as_str()) {
        (true, _) => format!("/{joined}{last}"),
        (false, "") => format!(".{last}"),
        (false, _) => format!("{joined}{last}"),
    }
}

/// Joins with `/`, skips empty parts and resolves `.` and `..`; `.` when nothing is left.
pub fn join(base: &str, parts: &[&str]) -> String {
    let given: Vec<&str> = std::iter::once(base).chain(parts.iter().copied()).filter(|part| !part.is_empty()).collect();
    normalize(&given.join("/"))
}

/// The last part of a path, trailing slashes aside.
pub fn basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
}

fn segments(path: &str) -> Vec<String> {
    let absolute = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("{}/{path}", std::env::current_dir().map(|cwd| cwd.to_string_lossy().into_owned()).unwrap_or_default())
    };
    normalize(&absolute).split('/').filter(|part| !part.is_empty()).map(str::to_owned).collect()
}

/// The way from one path to another, both taken from the current directory; empty when they are the same.
pub fn relative(from: &str, to: &str) -> String {
    let (from, to) = (segments(from), segments(to));
    let shared = from.iter().zip(&to).take_while(|(left, right)| left == right).count();
    let up = std::iter::repeat_n("..", from.len() - shared);
    up.chain(to[shared..].iter().map(String::as_str)).collect::<Vec<_>>().join("/")
}

pub fn modified_ms(metadata: &Metadata) -> f64 {
    metadata.mtime() as f64 * 1000.0 + metadata.mtime_nsec() as f64 / 1e6
}

pub fn names_in(directory: &str) -> io::Result<Vec<String>> {
    fs::read_dir(directory)?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect()
}

/// Bytes that are not UTF-8 become U+FFFD instead of an error.
pub fn read_text(path: &str) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 경로를_이으면서_군더더기를_없앤다() {
        let cases: [(&str, &[&str], &str); 14] = [
            ("/a", &["../b"], "/b"),
            ("/a/", &["/b"], "/a/b"),
            ("a", &["./b", "..", "c/"], "a/c/"),
            ("", &[""], "."),
            ("/a", &[""], "/a"),
            ("/", &[".."], "/"),
            ("..", &["a"], "../a"),
            ("a/..", &[""], "."),
            ("a/../", &[], "./"),
            ("/a//b/./c/", &[], "/a/b/c/"),
            ("a", &["/abs"], "a/abs"),
            ("../..", &["../a"], "../../../a"),
            ("", &["a"], "a"),
            ("/a/", &[".claude", "skills"], "/a/.claude/skills"),
        ];
        for (base, parts, expected) in cases {
            assert_eq!(join(base, parts), expected, "{base} {parts:?}");
        }
    }

    #[test]
    fn 마지막_이름은_끝의_빗금을_뺀_것이다() {
        for (path, expected) in [("/a/b/", "b"), ("/", ""), ("", ""), (".", "."), ("..", ".."), ("/a/..", ".."), ("//", ""), ("a//", "a")] {
            assert_eq!(basename(path), expected, "{path}");
        }
    }

    #[test]
    fn 상대_경로는_위로_올라간_만큼_점을_쓴다() {
        for (from, to, expected) in [("/a/b", "/a/b/c/d", "c/d"), ("/a/b/", "/a/b", ""), ("/a/b", "/a/c", "../c"), ("/", "/a", "a"), ("/a/../b", "/b/x", "x")] {
            assert_eq!(relative(from, to), expected, "{from} {to}");
        }
    }
}
