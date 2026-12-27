//! Just enough YAML to edit a Hermes `config.yaml` without changing what the
//! rest of it means.
//!
//! Hermes reads YAML 1.1 (`yes` is true, `1:30` is a number). Rather than
//! reinterpret values, a plain (unquoted) scalar is kept exactly as written and
//! written back the same way. Quoted and block scalars are strings, and are
//! quoted again unless they cannot be mistaken for anything else. Comments are
//! lost, as they are with the Mac app's `hermes.py`.

use std::collections::HashMap;

use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    /// Unquoted text, in the file's own spelling: may be a number, bool or null.
    Plain(String),
    /// Always a string.
    Str(String),
    Seq(Vec<Node>),
    Map(Map),
}

/// An insertion-ordered mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Map(pub Vec<(Node, Node)>);

impl Node {
    pub fn text(&self) -> Option<&str> {
        match self {
            Node::Plain(s) | Node::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&Map> {
        match self {
            Node::Map(m) => Some(m),
            _ => None,
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Node::Plain(s) if matches!(s.as_str(), "~" | "null" | "Null" | "NULL"))
    }
}

impl Map {
    fn position(&self, key: &str) -> Option<usize> {
        self.0.iter().position(|(k, _)| k.text() == Some(key))
    }

    pub fn get(&self, key: &str) -> Option<&Node> {
        self.position(key).map(|i| &self.0[i].1)
    }

    /// The value as text, unless it is absent or null.
    pub fn get_text(&self, key: &str) -> Option<&str> {
        self.get(key).filter(|n| !n.is_null()).and_then(Node::text)
    }

    pub fn set(&mut self, key: &str, value: Node) {
        match self.position(key) {
            Some(i) => self.0[i].1 = value,
            None => self.0.push((Node::Str(key.to_string()), value)),
        }
    }

    pub fn remove(&mut self, key: &str) {
        self.0.retain(|(k, _)| k.text() != Some(key));
    }

    /// Take the mapping at `key` out, or an empty one if it is not a mapping.
    /// Put it back with `set`, which keeps its place.
    pub fn map_at(&self, key: &str) -> Map {
        self.get(key)
            .and_then(Node::as_map)
            .cloned()
            .unwrap_or_default()
    }

    fn insert_parsed(&mut self, key: Node, value: Node) {
        match self.0.iter().position(|(k, _)| *k == key) {
            Some(i) => self.0[i].1 = value,
            None => self.0.push((key, value)),
        }
    }
}

// ── reading ──────────────────────────────────────────────────────────────────

/// Aliases are expanded, so bound how large a document may become.
const MAX_NODES: usize = 200_000;
const MAX_DEPTH: usize = 100;

struct Loader<'a> {
    parser: Parser<std::str::Chars<'a>>,
    anchors: HashMap<usize, (Node, usize)>,
    nodes: usize,
}

impl Loader<'_> {
    fn next(&mut self) -> Result<Event, String> {
        self.parser
            .next_token()
            .map(|(e, _)| e)
            .map_err(|e| e.to_string())
    }

    fn count(&mut self, n: usize) -> Result<(), String> {
        self.nodes = self.nodes.saturating_add(n);
        if self.nodes > MAX_NODES {
            return Err("the file is too large".into());
        }
        Ok(())
    }

    fn node(&mut self, event: Event, depth: usize) -> Result<Node, String> {
        if depth > MAX_DEPTH {
            return Err("the file is nested too deeply".into());
        }
        let before = self.nodes;
        self.count(1)?;
        let (node, anchor) = match event {
            Event::Scalar(value, style, anchor, tag) => (scalar(value, style, tag)?, anchor),
            Event::Alias(id) => {
                let (node, size) = self
                    .anchors
                    .get(&id)
                    .cloned()
                    .ok_or("an alias refers to itself")?;
                self.count(size)?;
                return Ok(node);
            }
            Event::SequenceStart(anchor, tag) => {
                standard_tag(tag, "seq")?;
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        Event::SequenceEnd => break,
                        e => items.push(self.node(e, depth + 1)?),
                    }
                }
                (Node::Seq(items), anchor)
            }
            Event::MappingStart(anchor, tag) => {
                standard_tag(tag, "map")?;
                let mut map = Map::default();
                let mut merged = Vec::new();
                loop {
                    let key = match self.next()? {
                        Event::MappingEnd => break,
                        e => self.node(e, depth + 1)?,
                    };
                    let event = self.next()?;
                    let value = self.node(event, depth + 1)?;
                    if key == Node::Plain("<<".into()) {
                        merged.push(value);
                    } else {
                        map.insert_parsed(key, value);
                    }
                }
                (Node::Map(merge(map, merged)?), anchor)
            }
            _ => return Err("unexpected end of the file".into()),
        };
        if anchor > 0 {
            self.anchors
                .insert(anchor, (node.clone(), self.nodes - before));
        }
        Ok(node)
    }
}

/// `<<: *defaults`: merged keys never override the mapping's own.
fn merge(own: Map, merged: Vec<Node>) -> Result<Map, String> {
    if merged.is_empty() {
        return Ok(own);
    }
    let mut out = Map::default();
    for source in merged {
        let sources = match source {
            Node::Seq(items) => items,
            one => vec![one],
        };
        for source in sources {
            let Node::Map(m) = source else {
                return Err("a << merge key must refer to a mapping".into());
            };
            for (k, v) in m.0 {
                if !out.0.iter().any(|(have, _)| *have == k) {
                    out.0.push((k, v));
                }
            }
        }
    }
    for (k, v) in own.0 {
        out.insert_parsed(k, v);
    }
    Ok(out)
}

const CORE: &str = "tag:yaml.org,2002:";

fn standard_tag(tag: Option<Tag>, kind: &str) -> Result<(), String> {
    match tag {
        None => Ok(()),
        Some(t) if t.handle == CORE && t.suffix == kind => Ok(()),
        Some(t) => Err(format!("it uses the YAML tag {}{}", t.handle, t.suffix)),
    }
}

fn scalar(value: String, style: TScalarStyle, tag: Option<Tag>) -> Result<Node, String> {
    if tag.is_some() {
        standard_tag(tag, "str")?;
        return Ok(Node::Str(value));
    }
    // A plain scalar folded over several lines can only be a string.
    Ok(if style == TScalarStyle::Plain && value.is_empty() {
        Node::Plain("null".into()) // `key:` with nothing after it
    } else if style == TScalarStyle::Plain && !value.contains('\n') {
        Node::Plain(value)
    } else {
        Node::Str(value)
    })
}

/// Parse a single document. `None` for an empty file.
pub fn parse(text: &str) -> Result<Option<Node>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut loader = Loader {
        parser: Parser::new_from_str(text),
        anchors: HashMap::new(),
        nodes: 0,
    };
    let mut document = None;
    loop {
        match loader.next()? {
            Event::StreamEnd => return Ok(document),
            Event::StreamStart | Event::DocumentEnd | Event::Nothing => {}
            Event::DocumentStart => {
                if document.is_some() {
                    return Err("it holds more than one YAML document".into());
                }
                let event = loader.next()?;
                document = Some(loader.node(event, 0)?);
            }
            _ => return Err("unexpected content".into()),
        }
    }
}

// ── writing ──────────────────────────────────────────────────────────────────

/// Block style, laid out like PyYAML's `safe_dump`.
pub fn emit(map: &Map) -> String {
    let mut out = String::new();
    if map.0.is_empty() {
        out.push_str("{}\n");
    } else {
        emit_map(&mut out, map, 0, false);
    }
    out
}

fn pad(out: &mut String, indent: usize) {
    out.extend(std::iter::repeat_n(' ', indent));
}

fn emit_map(out: &mut String, map: &Map, indent: usize, first_inline: bool) {
    for (i, (key, value)) in map.0.iter().enumerate() {
        if i > 0 || !first_inline {
            pad(out, indent);
        }
        match key {
            Node::Seq(_) | Node::Map(_) => out.push_str("? "), // unreachable for real configs
            _ => {}
        }
        out.push_str(&inline(key));
        out.push(':');
        match value {
            Node::Map(m) if !m.0.is_empty() => {
                out.push('\n');
                emit_map(out, m, indent + 2, false);
            }
            Node::Seq(s) if !s.is_empty() => {
                out.push('\n');
                emit_seq(out, s, indent, false);
            }
            v => {
                out.push(' ');
                out.push_str(&inline(v));
                out.push('\n');
            }
        }
    }
}

fn emit_seq(out: &mut String, items: &[Node], indent: usize, first_inline: bool) {
    for (i, item) in items.iter().enumerate() {
        if i > 0 || !first_inline {
            pad(out, indent);
        }
        out.push_str("- ");
        match item {
            Node::Map(m) if !m.0.is_empty() => emit_map(out, m, indent + 2, true),
            Node::Seq(s) if !s.is_empty() => emit_seq(out, s, indent + 2, true),
            v => {
                out.push_str(&inline(v));
                out.push('\n');
            }
        }
    }
}

fn inline(node: &Node) -> String {
    match node {
        Node::Plain(s) => s.clone(),
        Node::Str(s) => string(s),
        Node::Seq(s) if s.is_empty() => "[]".into(),
        Node::Map(m) if m.0.is_empty() => "{}".into(),
        // only reachable for a collection used as a key
        Node::Seq(s) => format!(
            "[{}]",
            s.iter().map(quoted_inline).collect::<Vec<_>>().join(", ")
        ),
        Node::Map(m) => format!(
            "{{{}}}",
            m.0.iter()
                .map(|(k, v)| format!("{}: {}", quoted_inline(k), quoted_inline(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn quoted_inline(node: &Node) -> String {
    match node {
        Node::Str(s) => quote(s),
        other => inline(other),
    }
}

/// Unquoted only when no YAML version could read it as anything but this string.
fn string(s: &str) -> String {
    const RESERVED: [&str; 9] = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"];
    let safe = s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && !s.ends_with(':')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./:@+".contains(c))
        && !RESERVED.iter().any(|r| s.eq_ignore_ascii_case(r));
    if safe {
        s.to_string()
    } else {
        quote(s)
    }
}

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (0x7F..=0x9F).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02X}", c as u32))
            }
            '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}' => {
                out.push_str(&format!("\\u{:04X}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(text: &str) -> String {
        let Some(Node::Map(m)) = parse(text).unwrap() else {
            panic!("not a map")
        };
        let out = emit(&m);
        assert_eq!(parse(&out).unwrap(), Some(Node::Map(m)), "{out}");
        out
    }

    #[test]
    fn keeps_the_spelling_of_plain_values() {
        let text = "a: yes\nb: 'yes'\nc: 1:30\nd: 0x1F\ne: ~\nf: 2026-01-02\ng: \"123\"\n";
        let out = round_trip(text);
        for line in [
            "a: yes",
            "b: \"yes\"",
            "c: 1:30",
            "d: 0x1F",
            "e: ~",
            "f: 2026-01-02",
            "g: \"123\"",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line} in\n{out}");
        }
    }

    #[test]
    fn nests_collections() {
        let text = "list:\n- a\n- k: 1\n  l:\n  - 2\n- - x\n  - y\nempty: {}\nnone: []\nblank:\n";
        assert_eq!(round_trip(text), text.replace("blank:\n", "blank: null\n"));
    }

    #[test]
    fn quotes_awkward_strings() {
        let out = round_trip("a: |\n  two\n  lines\nb: \"tab\\there # not a comment: x\"\nc: 'it''s'\n\"on\": héllo ☃\n");
        assert!(out.contains("a: \"two\\nlines\\n\""), "{out}");
    }

    #[test]
    fn expands_aliases_and_merge_keys() {
        let out = round_trip("base: &b\n  x: 1\n  y: 2\nuse:\n  <<: *b\n  y: 3\nagain: *b\n");
        assert_eq!(
            out,
            "base:\n  x: 1\n  y: 2\nuse:\n  x: 1\n  y: 3\nagain:\n  x: 1\n  y: 2\n"
        );
    }

    #[test]
    fn refuses_what_it_cannot_preserve() {
        assert!(parse("a: !custom 1\n").is_err());
        assert!(parse("a: 1\n---\nb: 2\n").is_err());
        assert!(parse("a: [1,\n").is_err());
        let mut bomb = String::from("a: &a [x,x,x,x,x,x,x,x,x,x]\n");
        for (name, previous) in [
            ("b", "a"),
            ("c", "b"),
            ("d", "c"),
            ("e", "d"),
            ("f", "e"),
            ("g", "f"),
        ] {
            let refs = vec![format!("*{previous}"); 10].join(",");
            bomb.push_str(&format!("{name}: &{name} [{refs}]\n"));
        }
        assert!(parse(&bomb).is_err());
        assert_eq!(parse("").unwrap(), None);
        assert_eq!(parse("# only a comment\n").unwrap(), None);
    }
}
