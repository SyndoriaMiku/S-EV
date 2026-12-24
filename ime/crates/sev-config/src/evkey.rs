//! EVKey `setting.tree` compatibility for per-application exclusions.
//!
//! EVKey stores per-application settings in a UTF-16LE tree file. An app is excluded
//! when its `special_cases` entry disables Vietnamese (`vn=2`), or when it appears in
//! `blacklist` / `off_vn`. Entries in `on_vn` or `vn=1` override exclusions.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

#[derive(Debug)]
pub enum EvKeyError {
    Io(std::io::Error),
    InvalidUtf16,
}

impl fmt::Display for EvKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::InvalidUtf16 => write!(f, "invalid UTF-16 setting file"),
        }
    }
}

impl std::error::Error for EvKeyError {}

impl From<std::io::Error> for EvKeyError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug, Clone)]
struct Node {
    name: String,
    value: Option<String>,
    children: Vec<Node>,
    raw_comment: Option<String>,
}

impl Node {
    fn section(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: None,
            children: Vec::new(),
            raw_comment: None,
        }
    }

    fn value(name: &str, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: Some(value.to_owned()),
            children: Vec::new(),
            raw_comment: None,
        }
    }
}

fn parse_tree(text: &str) -> Vec<Node> {
    let mut roots = Vec::new();
    let mut stack: Vec<Node> = Vec::new();
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            let node = Node {
                name: String::new(),
                value: None,
                children: Vec::new(),
                raw_comment: Some(raw.to_owned()),
            };
            if let Some(parent) = stack.last_mut() {
                parent.children.push(node);
            } else {
                roots.push(node);
            }
            continue;
        }
        if let Some(name) = line.strip_suffix('{') {
            stack.push(Node::section(name.trim()));
            continue;
        }
        if line == "}" {
            if let Some(node) = stack.pop() {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    roots.push(node);
                }
            }
            continue;
        }
        let node = if let Some((name, value)) = line.split_once('=') {
            Node::value(name.trim(), value.trim())
        } else {
            Node::value(line, "1")
        };
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        } else {
            roots.push(node);
        }
    }
    while let Some(node) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        } else {
            roots.push(node);
        }
    }
    roots
}

fn render_tree(nodes: &[Node], depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth);
    for node in nodes {
        if let Some(comment) = &node.raw_comment {
            out.push_str(comment);
            out.push_str("\r\n");
        } else if let Some(value) = &node.value {
            out.push_str(&format!("{indent}{}={value}\r\n", node.name));
        } else {
            out.push_str(&format!("{indent}{}{{\r\n", node.name));
            render_tree(&node.children, depth + 1, out);
            out.push_str(&format!("{indent}}}\r\n"));
        }
    }
}

fn decode_key(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '%'
            && index + 5 <= chars.len()
            && chars[index + 1..index + 5]
                .iter()
                .all(|c| c.is_ascii_hexdigit())
        {
            let hex: String = chars[index + 1..index + 5].iter().collect();
            if let Ok(code) = u32::from_str_radix(&hex, 16) {
                if let Some(decoded) = char::from_u32(code) {
                    out.push(decoded);
                    index += 5;
                    continue;
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn encode_key(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("%{unit:04X}"));
            }
        }
    }
    out
}

fn app_name(raw: &str) -> Option<String> {
    let decoded = decode_key(raw);
    let base = decoded
        .rsplit(['\\', '/'])
        .next()
        .map(str::trim)
        .filter(|name| !name.is_empty())?;
    Some(base.to_ascii_lowercase())
}

fn numeric(node: &Node) -> Option<i64> {
    node.value.as_ref().and_then(|value| value.parse().ok())
}

fn is_nonzero(node: &Node) -> bool {
    node.value
        .as_deref()
        .is_none_or(|value| value.trim() != "0")
}

/// Extracts excluded application basenames from EVKey `setting.tree` text.
pub fn parse_exclusions(text: &str) -> Vec<String> {
    let roots = parse_tree(text);
    let mut excluded = BTreeSet::new();

    for section_name in ["blacklist", "off_vn"] {
        if let Some(section) = roots
            .iter()
            .find(|node| node.name == section_name && node.value.is_none())
        {
            for child in &section.children {
                if is_nonzero(child) {
                    if let Some(name) = app_name(&child.name) {
                        excluded.insert(name);
                    }
                }
            }
        }
    }

    if let Some(section) = roots
        .iter()
        .find(|node| node.name == "special_cases" && node.value.is_none())
    {
        for entry in &section.children {
            let Some(name) = app_name(&entry.name) else {
                continue;
            };
            let Some(vn) = entry
                .children
                .iter()
                .find(|node| node.name == "vn")
                .and_then(numeric)
            else {
                continue;
            };
            match vn {
                2 => {
                    excluded.insert(name);
                }
                1 => {
                    excluded.remove(&name);
                }
                _ => {}
            }
        }
    }

    if let Some(section) = roots
        .iter()
        .find(|node| node.name == "on_vn" && node.value.is_none())
    {
        for child in &section.children {
            if is_nonzero(child) {
                if let Some(name) = app_name(&child.name) {
                    excluded.remove(&name);
                }
            }
        }
    }

    excluded.into_iter().collect()
}

fn insert_or_update_entry(children: &mut Vec<Node>, app: &str) {
    let key = encode_key(app);
    if let Some(entry) = children.iter_mut().find(|node| {
        node.value.is_none()
            && node.raw_comment.is_none()
            && decode_key(&node.name).eq_ignore_ascii_case(app)
    }) {
        if let Some(vn) = entry.children.iter_mut().find(|node| node.name == "vn") {
            vn.value = Some("2".to_owned());
        } else {
            entry.children.push(Node::value("vn", "2"));
        }
        return;
    }
    let entry = Node {
        name: key,
        value: None,
        children: vec![
            Node::value("cs", "-1"),
            Node::value("im", "-1"),
            Node::value("me", "0"),
            Node::value("vn", "2"),
        ],
        raw_comment: None,
    };
    children.push(entry);
}

/// Adds or updates EVKey `special_cases` entries (`vn=2`) for the given apps.
/// Other EVKey entries and settings are preserved.
pub fn merge_exclusions(text: &str, apps: &[String]) -> String {
    let mut roots = parse_tree(text);
    let normalized: Vec<String> = apps.iter().filter_map(|app| app_name(app)).collect();
    if normalized.is_empty() {
        let mut out = String::new();
        render_tree(&roots, 0, &mut out);
        return out;
    }
    let section_index = roots
        .iter()
        .position(|node| node.name == "special_cases" && node.value.is_none())
        .unwrap_or_else(|| {
            roots.push(Node::section("special_cases"));
            roots.len() - 1
        });
    for app in &normalized {
        insert_or_update_entry(&mut roots[section_index].children, app);
    }
    let mut out = String::new();
    render_tree(&roots, 0, &mut out);
    out
}

/// Decodes EVKey setting bytes (UTF-16LE with BOM, with UTF-8 fallback).
pub fn decode_setting(bytes: &[u8]) -> Result<String, EvKeyError> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect();
        String::from_utf16(&units).map_err(|_| EvKeyError::InvalidUtf16)
    } else {
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Encodes EVKey setting text as UTF-16LE with BOM and CRLF line endings.
pub fn encode_setting(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// Reads excluded app basenames from an EVKey `setting.tree` file.
pub fn load_exclusions(path: &Path) -> Result<Vec<String>, EvKeyError> {
    let bytes = std::fs::read(path)?;
    let text = decode_setting(&bytes)?;
    Ok(parse_exclusions(&text))
}

/// Writes an updated EVKey `setting.tree`, keeping a `.bak` copy of the old file.
pub fn save_merged_exclusions(path: &Path, apps: &[String]) -> Result<(), EvKeyError> {
    let original = std::fs::read(path)?;
    let text = decode_setting(&original)?;
    let updated = merge_exclusions(&text, apps);
    let backup = path.with_extension("tree.bak");
    std::fs::write(&backup, &original)?;
    std::fs::write(path, encode_setting(&updated))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# EVKey tree storage\r\n\
blacklist{\r\n\
}\r\n\
off_vn{\r\n\
}\r\n\
on_vn{\r\n\
}\r\n\
setting{\r\n\
  MKey=6\r\n\
}\r\n\
special_cases{\r\n\
  afk%0020journey.exe{\r\n\
    cs=-1\r\n\
    im=-1\r\n\
    me=0\r\n\
    vn=2\r\n\
  }\r\n\
  chrome.exe{\r\n\
    cs=-1\r\n\
    im=-1\r\n\
    me=0\r\n\
    vn=1\r\n\
  }\r\n\
}\r\n";

    #[test]
    fn parses_special_cases_vn_disabled_and_decodes_percent_keys() {
        assert_eq!(parse_exclusions(SAMPLE), vec!["afk journey.exe"]);
    }

    #[test]
    fn respects_blacklist_off_vn_and_on_vn_overrides() {
        let text = "blacklist{\r\n  legacy.exe=1\r\n}\r\noff_vn{\r\n  off.exe=1\r\n}\r\non_vn{\r\n  off.exe=1\r\n}\r\nspecial_cases{\r\n  off.exe{\r\n    vn=2\r\n  }\r\n}\r\n";
        assert_eq!(parse_exclusions(text), vec!["legacy.exe"]);
    }

    #[test]
    fn merge_preserves_other_sections_and_updates_existing_entry() {
        let merged = merge_exclusions(
            SAMPLE,
            &["afk journey.exe".to_owned(), "New App.exe".to_owned()],
        );
        assert!(merged.contains("MKey=6"));
        assert!(merged.contains("  afk%0020journey.exe{\r\n"));
        assert!(merged.contains("  new%0020app.exe{\r\n"));
        assert!(merged.contains("    vn=2"));
        let exclusions = parse_exclusions(&merged);
        assert_eq!(exclusions, vec!["afk journey.exe", "new app.exe"]);
    }

    #[test]
    fn merge_sets_vn_two_on_existing_entry_without_overwriting_other_fields() {
        let merged = merge_exclusions(SAMPLE, &["chrome.exe".to_owned()]);
        assert!(
            merged.contains("  chrome.exe{\r\n    cs=-1\r\n    im=-1\r\n    me=0\r\n    vn=2\r\n")
        );
        assert_eq!(
            parse_exclusions(&merged),
            vec!["afk journey.exe", "chrome.exe"]
        );
    }

    #[test]
    fn round_trips_utf16le_with_bom() {
        let bytes = encode_setting(SAMPLE);
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        assert_eq!(decode_setting(&bytes).unwrap(), SAMPLE);
        assert!(matches!(
            decode_setting(&[0xFF, 0xFE, 0x00, 0xD8]),
            Err(EvKeyError::InvalidUtf16)
        ));
    }
}
