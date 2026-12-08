use super::protocol::*;
use serde_json::{Value, json};

#[test]
fn utf16_offsets_handle_surrogates_crlf_and_invalid_positions() {
    let text = "é😀\r\nfn test() {}\n";
    assert_eq!(
        position(text, 2),
        Position {
            line: 0,
            character: 3
        }
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 0,
                character: 3
            }
        ),
        Some(2)
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 0,
                character: 2
            }
        ),
        None
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 1,
                character: 0
            }
        ),
        Some(4)
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 3,
                character: 0
            }
        ),
        None
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 0,
                character: 4
            }
        ),
        None
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 2,
                character: 0
            }
        ),
        Some(text.chars().count())
    );
}
#[test]
fn incremental_replacement_round_trips_edits() {
    for (old, new) in [
        ("é😀 one\r\nend", "é😀 two\r\nend"),
        ("", "😀"),
        ("hello", ""),
        ("abc", "a\nβc"),
        ("unchanged", "unchanged"),
        ("a\r\nb", "a\nb"),
        ("a\nb", "a\r\nb"),
        ("a\r\nb", "a\r\nβ"),
        ("a\r\nb", "a\rX\nb"),
    ] {
        let edit = change(old, new);
        let range: Range = serde_json::from_value(edit["range"].clone()).unwrap();
        let start = offset(old, range.start).unwrap();
        let end = offset(old, range.end).unwrap();
        let result = old.chars().take(start).collect::<String>()
            + edit["text"].as_str().unwrap()
            + &old.chars().skip(end).collect::<String>();
        assert_eq!(result, new);
    }
}
fn range(start: (u32, u32), end: (u32, u32)) -> Value {
    json!({"start":{"line":start.0,"character":start.1},"end":{"line":end.0,"character":end.1}})
}
#[test]
fn hierarchical_and_flat_symbols_have_safe_targets() {
    let text = "GLOBAL = 1\ndef f(): pass\nclass C:\n    def m(self):\n        pass\n";
    let symbols_json = json!([
        {"name":"GLOBAL","kind":13,"range":range((0,0),(0,10)),"selectionRange":range((0,0),(0,6))},
        {"name":"f","kind":12,"range":range((1,0),(1,13)),"selectionRange":range((1,4),(1,5))},
        {"name":"C","kind":5,"range":range((2,0),(4,12)),"selectionRange":range((2,6),(2,7)),
         "children":[{"name":"m","kind":6,"range":range((3,4),(4,12)),"selectionRange":range((3,8),(3,9))}]},
        {"name":"Independent","kind":8,"range":range((4,8),(4,12)),"selectionRange":range((4,8),(4,12))}
    ]);
    let list = symbols(&symbols_json, text, "file:///a.py").unwrap();
    assert_eq!(
        list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["GLOBAL", "f", "C", "m", "Independent"]
    );
    assert_eq!(list[3].parent, Some(2));
    assert_eq!(list[4].parent, None);
    assert_eq!(list[3].target.document_offset(), text.find("m(self)"));
    let flat = json!([
        {"name":"C","kind":5,"location":{"uri":"file:///a.py","range":range((2,0),(4,12))}},
        {"name":"m","kind":6,"containerName":"C","location":{"uri":"file:///a.py","range":range((3,8),(3,9))}},
        {"name":"other","location":{"uri":"file:///else.py","range":range((9,0),(9,1))}}
    ]);
    let list = symbols(&flat, text, "file:///a.py").unwrap();
    assert_eq!(list.len(), 3);
    assert!(
        list.iter()
            .all(|symbol| symbol.parent.is_none() && symbol.scope.is_none())
    );
    assert_eq!(list[1].container.as_deref(), Some("C"));
    assert_eq!(list[1].target.document_offset(), text.find("m(self)"));
    assert!(
        matches!(&list[2].target, SymbolTarget::File { uri, position }
        if uri == "file:///else.py" && position.line == 9)
    );
    for empty in [json!(null), json!([])] {
        assert!(symbols(&empty, text, "file:///a.py").unwrap().is_empty());
    }
    let invalid = json!([{"name":"bad","range":range((99,0),(99,3))}]);
    assert!(symbols(&invalid, text, "file:///a.py").unwrap().is_empty());
}
