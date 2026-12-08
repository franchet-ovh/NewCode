//! Small, bounded LSP wire and position helpers. Offsets in the editor are characters.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const MAX_SYMBOLS: usize = 20_000;

#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Position {
    pub line: u32,
    pub character: u32,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) struct Range {
    pub start: Position,
    pub end: Position,
}

pub(crate) fn position(text: &str, offset: usize) -> Position {
    let mut p = Position::default();
    for ch in text.chars().take(offset) {
        if ch == '\n' {
            p.line += 1;
            p.character = 0;
        } else {
            p.character += ch.len_utf16() as u32;
        }
    }
    p
}
pub(crate) struct Positions {
    units: Vec<u32>,
    lines: Vec<(usize, usize)>,
}
impl Positions {
    pub(crate) fn new(text: &str) -> Self {
        let mut units = vec![0];
        let mut count = 0u32;
        for ch in text.chars() {
            if ch.len_utf16() == 2 {
                units.push(u32::MAX);
            }
            count += 1;
            units.push(count);
        }
        let mut lines = Vec::new();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            lines.push((
                start,
                line.trim_end_matches(['\r', '\n']).encode_utf16().count(),
            ));
            start += line.encode_utf16().count();
        }
        if text.is_empty() || text.ends_with('\n') {
            lines.push((start, 0));
        }
        Self { units, lines }
    }
    pub(crate) fn offset(&self, p: Position) -> Option<usize> {
        let (start, len) = *self.lines.get(p.line as usize)?;
        if p.character as usize > len {
            return None;
        }
        let offset = *self.units.get(start + p.character as usize)?;
        (offset != u32::MAX).then_some(offset as usize)
    }
}
pub(crate) fn offset(text: &str, p: Position) -> Option<usize> {
    Positions::new(text).offset(p)
}

#[derive(Clone, Debug)]
pub(crate) struct Symbol {
    pub name: String,
    pub kind: u32,
    pub target: SymbolTarget,
    pub scope: Option<(usize, usize)>,
    pub line: u32,
    pub parent: Option<usize>,
    pub container: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum SymbolTarget {
    Document(usize),
    File { uri: String, position: Position },
}

impl SymbolTarget {
    pub fn document_offset(&self) -> Option<usize> {
        match self {
            Self::Document(offset) => Some(*offset),
            Self::File { .. } => None,
        }
    }
}

pub(crate) fn symbols(value: &Value, text: &str, uri: &str) -> Result<Vec<Symbol>, String> {
    if value.is_null() || value.as_array().is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    if !value.is_array() {
        return Err("Invalid document symbols response".into());
    }

    fn walk(
        value: &Value,
        positions: &Positions,
        uri: &str,
        parent: Option<usize>,
        depth: usize,
        out: &mut Vec<Symbol>,
    ) -> Result<(), String> {
        for item in value.as_array().into_iter().flatten() {
            if depth >= 64 {
                return Err("Symbol nesting exceeds 64 levels".into());
            }
            if out.len() >= MAX_SYMBOLS {
                return Err("Symbol limit exceeded (20,000)".into());
            }
            let Some(name) = item["name"].as_str().filter(|name| !name.trim().is_empty()) else {
                continue;
            };
            let location = item.get("location");
            let (target, scope, position, container) = if let Some(location) = location {
                let (Some(file), Ok(range)) = (
                    location["uri"].as_str(),
                    Range::deserialize(&location["range"]),
                ) else {
                    continue;
                };
                let target = if file == uri {
                    let Some(offset) = positions.offset(range.start) else {
                        continue;
                    };
                    SymbolTarget::Document(offset)
                } else {
                    SymbolTarget::File {
                        uri: file.into(),
                        position: range.start,
                    }
                };
                let container = item["containerName"]
                    .as_str()
                    .filter(|name| !name.trim().is_empty())
                    .map(|name| name.chars().take(512).collect());
                (target, None, range.start, container)
            } else {
                let Ok(range) = Range::deserialize(&item["range"]) else {
                    continue;
                };
                let selection = Range::deserialize(&item["selectionRange"]).unwrap_or(range);
                let (Some(start), Some(end), Some(target)) = (
                    positions.offset(range.start),
                    positions.offset(range.end),
                    positions.offset(selection.start),
                ) else {
                    continue;
                };
                if target < start || target > end {
                    continue;
                }
                (
                    SymbolTarget::Document(target),
                    Some((start, end)),
                    selection.start,
                    None,
                )
            };
            let index = out.len();
            out.push(Symbol {
                name: name.chars().take(512).collect(),
                kind: item["kind"].as_u64().unwrap_or(0) as u32,
                target,
                scope,
                line: position.line.saturating_add(1),
                parent,
                container,
            });
            if location.is_none() {
                walk(
                    &item["children"],
                    positions,
                    uri,
                    Some(index),
                    depth + 1,
                    out,
                )?;
            }
        }
        Ok(())
    }
    let mut result = Vec::new();
    walk(value, &Positions::new(text), uri, None, 0, &mut result)?;
    Ok(result)
}

/// One replacement spanning the changed middle, computed on Unicode boundaries.
pub(crate) fn change(old: &str, new: &str) -> Value {
    let mut prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .count();
    fn splits_crlf(text: &str, index: usize) -> bool {
        index > 0
            && text.chars().nth(index - 1) == Some('\r')
            && text.chars().nth(index) == Some('\n')
    }
    if splits_crlf(old, prefix) || splits_crlf(new, prefix) {
        prefix -= 1;
    }
    let old_rest: String = old.chars().skip(prefix).collect();
    let new_rest: String = new.chars().skip(prefix).collect();
    let mut suffix = old_rest
        .chars()
        .rev()
        .zip(new_rest.chars().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_len = old.chars().count();
    let new_len = new.chars().count();
    if splits_crlf(old, old_len - suffix) || splits_crlf(new, new_len - suffix) {
        suffix = suffix.saturating_sub(1);
    }
    let end = old_len - suffix;
    let replacement: String = new_rest
        .chars()
        .take(new_rest.chars().count() - suffix)
        .collect();
    serde_json::json!({"range": {"start": position(old, prefix), "end": position(old, end)}, "text": replacement})
}
