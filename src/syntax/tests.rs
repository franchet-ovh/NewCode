use super::language;
#[test]
fn language_labels_distinguish_shared_highlighter_families() {
    for (ext, expected) in [
        ("js", "JavaScript"),
        ("jsx", "JavaScript JSX"),
        ("ts", "TypeScript"),
        ("tsx", "TypeScript TSX"),
    ] {
        assert_eq!(language(ext), (expected, "js"));
    }
    assert_eq!(language("rs"), ("Rust", "rust"));
    assert_eq!(language("unknown"), ("Plain Text", "plain"));
    assert_eq!(language(""), ("Plain Text", "plain"));
}
