use std::cell::Cell;
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

enum Node {
    Char(char),
    Any,
    Star,
    Class { negated: bool, ranges: Vec<(char, char)> },
    Group { repeat: Repeat, choices: Vec<Vec<Node>> },
}

#[derive(Clone, Copy, PartialEq)]
enum Repeat {
    One,
    Optional,
    Many,
    Any,
    Not,
}

type Spots = BTreeSet<usize>;

const MOST_GROUPS: usize = 200;
const MOST_STEPS: usize = 10_000;

fn spend(left: &Cell<usize>) -> bool {
    let enough = left.get() > 0;
    left.set(left.get().saturating_sub(1));
    enough
}

fn class_at(chars: &[char], open: usize) -> Option<(Node, usize)> {
    let mut at = open + 1;
    let negated = matches!(chars.get(at), Some('!' | '^'));
    at += usize::from(negated);
    let mut ranges = Vec::new();
    let first = at;
    let take = |at: &mut usize| -> Option<char> {
        if chars.get(*at) == Some(&'\\') {
            *at += 1;
        }
        let c = chars.get(*at).copied();
        *at += 1;
        c
    };
    loop {
        if chars.get(at)? == &']' && at > first {
            return Some((Node::Class { negated, ranges }, at + 1));
        }
        let low = take(&mut at)?;
        let ranged = chars.get(at) == Some(&'-') && chars.get(at + 1).is_some_and(|next| *next != ']');
        let high = if ranged {
            at += 1;
            take(&mut at)?
        } else {
            low
        };
        ranges.push((low, high));
    }
}

fn group_at(chars: &[char], mut at: usize, separator: char, close: char, repeat: Repeat, groups: &Cell<usize>) -> Option<(Node, usize)> {
    let mut choices = Vec::new();
    loop {
        let (nodes, next) = sequence(chars, at, &[separator, close], groups);
        choices.push(nodes);
        match chars.get(next)? {
            c if *c == close => return Some((Node::Group { repeat, choices }, next + 1)),
            _ => at = next + 1,
        }
    }
}

fn sequence(chars: &[char], mut at: usize, stops: &[char], groups: &Cell<usize>) -> (Vec<Node>, usize) {
    let mut nodes = Vec::new();
    while let Some(c) = chars.get(at).copied().filter(|c| !stops.contains(c)) {
        let repeat = match c {
            '@' => Some(Repeat::One),
            '?' => Some(Repeat::Optional),
            '+' => Some(Repeat::Many),
            '*' => Some(Repeat::Any),
            '!' => Some(Repeat::Not),
            _ => None,
        };
        let nested = match (c, repeat) {
            ('[', _) if spend(groups) => class_at(chars, at),
            ('{', _) if spend(groups) => group_at(chars, at + 1, ',', '}', Repeat::One, groups),
            (_, Some(repeat)) if chars.get(at + 1) == Some(&'(') && spend(groups) => group_at(chars, at + 2, '|', ')', repeat, groups),
            _ => None,
        };
        if let Some((node, next)) = nested {
            nodes.push(node);
            at = next;
            continue;
        }
        at += 1;
        nodes.push(match c {
            '*' => Node::Star,
            '?' => Node::Any,
            '\\' if at < chars.len() => {
                at += 1;
                Node::Char(chars[at - 1])
            }
            c => Node::Char(c),
        });
    }
    (nodes, at)
}

fn step(from: &Spots, text: &[char], accepts: impl Fn(char) -> bool) -> Spots {
    from.iter().filter(|at| text.get(**at).is_some_and(|c| accepts(*c))).map(|at| at + 1).collect()
}

fn choose(choices: &[Vec<Node>], from: &Spots, text: &[char], steps: &Cell<usize>) -> Spots {
    choices.iter().flat_map(|nodes| ends(nodes, from.clone(), text, steps)).collect()
}

fn repeated(choices: &[Vec<Node>], mut seen: Spots, text: &[char], steps: &Cell<usize>) -> Spots {
    let mut fresh = seen.clone();
    while !fresh.is_empty() {
        fresh = choose(choices, &fresh, text, steps).difference(&seen).copied().collect();
        seen.extend(&fresh);
    }
    seen
}

fn ends(nodes: &[Node], from: Spots, text: &[char], steps: &Cell<usize>) -> Spots {
    nodes.iter().enumerate().fold(from, |from, (at, node)| match node {
        _ if !spend(steps) => Spots::new(),
        Node::Char(c) => step(&from, text, |next| next == *c),
        Node::Any => step(&from, text, |_| true),
        Node::Class { negated, ranges } => step(&from, text, |c| ranges.iter().any(|(low, high)| (*low..=*high).contains(&c)) != *negated),
        Node::Star => from.first().map_or_else(Spots::new, |first| (*first..=text.len()).collect()),
        Node::Group { repeat, choices } => match repeat {
            Repeat::One => choose(choices, &from, text, steps),
            Repeat::Optional => &choose(choices, &from, text, steps) | &from,
            Repeat::Many => repeated(choices, choose(choices, &from, text, steps), text, steps),
            Repeat::Any => repeated(choices, from, text, steps),
            Repeat::Not => from
                .iter()
                .filter(|start| !ends(&nodes[at + 1..], choose(choices, &Spots::from([**start]), text, steps), text, steps).contains(&text.len()))
                .flat_map(|start| *start..=text.len())
                .collect(),
        },
    })
}

pub(crate) struct NamePattern {
    negated: bool,
    nodes: Vec<Node>,
    hidden: bool,
}

impl NamePattern {
    pub(crate) fn new(pattern: &str) -> Self {
        let chars: Vec<char> = pattern.chars().collect();
        let bangs = chars.iter().enumerate().take_while(|(at, c)| **c == '!' && chars.get(at + 1) != Some(&'(')).count();
        NamePattern { negated: bangs % 2 == 1, nodes: sequence(&chars, bangs, &[], &Cell::new(MOST_GROUPS)).0, hidden: pattern.starts_with('.') }
    }

    pub(crate) fn matches(&self, name: &str) -> bool {
        let text: Vec<char> = name.chars().collect();
        ends(&self.nodes, Spots::from([0]), &text, &Cell::new(MOST_STEPS)).contains(&text.len()) != self.negated
    }
}

enum Part {
    Dots(String),
    Name(String),
    Pattern(NamePattern),
    Deep,
}

fn part_of(raw: &str) -> Part {
    match raw {
        "." | ".." => Part::Dots(raw.to_owned()),
        "**" => Part::Deep,
        _ if raw.contains(['*', '?', '[', '{', '!']) || raw.contains("@(") || raw.contains("+(") => Part::Pattern(NamePattern::new(raw)),
        _ => Part::Name(raw.to_owned()),
    }
}

struct Visit {
    directory: PathBuf,
    shown: String,
    part: usize,
}

pub(crate) struct GlobScan<Skip> {
    parts: Vec<Part>,
    visits: Vec<Visit>,
    found: VecDeque<String>,
    seen: HashSet<String>,
    skip: Skip,
}

impl<Skip: Fn(&str) -> bool> GlobScan<Skip> {
    pub(crate) fn new(root: &Path, pattern: &str, skip: Skip) -> Self {
        let parts: Vec<Part> = pattern.split('/').filter(|part| !part.is_empty()).map(part_of).collect();
        let absolute = pattern.starts_with('/');
        let plain = parts.iter().all(|part| matches!(part, Part::Name(_)));
        let barren = parts.is_empty() || pattern.ends_with('/') || (absolute && plain);
        let start = if absolute {
            Visit { directory: PathBuf::from("/"), shown: "/".to_owned(), part: 0 }
        } else {
            Visit { directory: root.to_owned(), shown: String::new(), part: 0 }
        };
        GlobScan { parts, visits: if barren { Vec::new() } else { vec![start] }, found: VecDeque::new(), seen: HashSet::new(), skip }
    }

    fn visit(&mut self, visit: Visit) {
        let last = visit.part + 1 == self.parts.len();
        let after_deep = visit.part > 0 && matches!(self.parts[visit.part - 1], Part::Deep);
        let below = |name: &str| (visit.directory.join(name), format!("{}{name}", visit.shown));
        let accepts: Box<dyn Fn(&str) -> bool> = match &self.parts[visit.part] {
            Part::Dots(dots) => {
                let beneath_deep = self.parts[..visit.part].iter().any(|part| matches!(part, Part::Deep));
                if !last && !beneath_deep {
                    let (directory, shown) = below(dots);
                    self.visits.push(Visit { directory, shown: format!("{shown}/"), part: visit.part + 1 });
                }
                return;
            }
            Part::Name(name) if !after_deep => {
                let (path, shown) = below(name);
                let kind = fs::metadata(&path);
                if last {
                    if kind.is_ok_and(|kind| kind.is_file()) {
                        self.found.push_back(shown);
                    }
                } else if kind.is_ok_and(|kind| kind.is_dir()) {
                    self.visits.push(Visit { directory: path, shown: format!("{shown}/"), part: visit.part + 1 });
                }
                return;
            }
            Part::Name(name) => Box::new(move |entry| entry == name),
            Part::Pattern(pattern) => Box::new(|entry| (pattern.hidden || !entry.starts_with('.')) && pattern.matches(entry)),
            Part::Deep => Box::new(|entry| !entry.starts_with('.')),
        };
        let deep = matches!(self.parts[visit.part], Part::Deep);
        if deep && !last {
            self.visits.push(Visit { directory: visit.directory.clone(), shown: visit.shown.clone(), part: visit.part + 1 });
        }
        for entry in fs::read_dir(&visit.directory).into_iter().flatten().flatten() {
            let (Ok(kind), Ok(name)) = (entry.file_type(), entry.file_name().into_string()) else { continue };
            if !accepts(&name) {
                continue;
            }
            let (path, shown) = below(&name);
            if kind.is_dir() && (deep || !last) {
                let shown = format!("{shown}/");
                if !(self.skip)(&shown) {
                    self.visits.push(Visit { directory: path, shown, part: if deep { visit.part } else { visit.part + 1 } });
                }
            } else if kind.is_file() && last {
                self.found.push_back(shown);
            }
        }
    }
}

impl<Skip: Fn(&str) -> bool> Iterator for GlobScan<Skip> {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        loop {
            while let Some(path) = self.found.pop_front() {
                if self.seen.insert(path.clone()) {
                    return Some(path);
                }
            }
            let visit = self.visits.pop()?;
            self.visit(visit);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Scan {
        pattern: String,
        found: Vec<String>,
    }

    #[derive(Deserialize)]
    struct Matched {
        pattern: String,
        matched: Vec<String>,
    }

    #[derive(Deserialize)]
    struct Cases {
        files: Vec<String>,
        directories: Vec<String>,
        links: Vec<(String, String)>,
        scans: Vec<Scan>,
        names: Vec<String>,
        matches: Vec<Matched>,
    }

    fn cases() -> Cases {
        serde_json::from_str(include_str!("../tests/golden/glob.json")).unwrap()
    }

    #[test]
    fn 이름을_기준값과_똑같이_맞춘다() {
        let cases = cases();
        let wrong: Vec<String> = cases
            .matches
            .iter()
            .filter_map(|case| {
                let pattern = NamePattern::new(&case.pattern);
                let got: Vec<&String> = cases.names.iter().filter(|name| pattern.matches(name)).collect();
                (got != case.matched.iter().collect::<Vec<_>>()).then(|| format!("{}: {got:?} != {:?}", case.pattern, case.matched))
            })
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn 겹치고_닫지_않은_묶음이_끝없어도_곧_끝난다() {
        let deep = |open: &str, close: &str| format!("{}a{}", open.repeat(100_000), close.repeat(100_000));
        let patterns = ["{".repeat(100_000), "@(".repeat(100_000), "[".repeat(100_000), deep("{", "}"), deep("+(", ")"), "!(a)".repeat(100)];
        for pattern in &patterns {
            assert!(!NamePattern::new(pattern).matches(&"a".repeat(200)), "{}", &pattern[..4]);
        }
        assert!(NamePattern::new(&format!("{}a{}", "{".repeat(100), "}".repeat(100))).matches("a"));
    }

    #[test]
    fn 폴더를_기준값과_똑같이_훑는다() {
        let cases = cases();
        let base = tempfile::tempdir().unwrap();
        let root = base.path().canonicalize().unwrap().join("root");
        for file in &cases.files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        for directory in &cases.directories {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        for (link, target) in &cases.links {
            symlink(root.join(target), root.join(link)).unwrap();
        }
        let place = root.to_str().unwrap();
        let wrong: Vec<String> = cases
            .scans
            .iter()
            .filter_map(|case| {
                let pattern = case.pattern.replace("ROOT", place);
                let mut got: Vec<String> = GlobScan::new(&root, &pattern, |_| false).map(|path| path.replace(place, "ROOT")).collect();
                got.sort_by(|left, right| jskit::text::compare(left, right));
                (got != case.found).then(|| format!("{}: {got:?} != {:?}", case.pattern, case.found))
            })
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
