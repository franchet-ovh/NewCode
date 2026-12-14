use super::*;
fn run(
    input: &str,
    start: usize,
    end: usize,
    config: Config,
    kind: &str,
    action: Action,
) -> (String, CCursorRange) {
    let mut text = input.to_owned();
    let mut cursor = CCursorRange::two(CCursor::new(start), CCursor::new(end));
    edit(&mut text, &mut cursor, config, kind, action, None);
    (text, cursor)
}
#[test]
fn workspace_fields_override_project_and_global_without_losing_false() {
    let global: Preferences = toml::from_str(
        "[defaults]\ntab_size=8\n[file_types.rust]\nindent_size=6\ninsert_spaces=true",
    )
    .unwrap();
    let workspace: Preferences =
        toml::from_str("[defaults]\ntab_size=6\n[file_types.rust]\ninsert_spaces=false").unwrap();
    let project = Overrides {
        tab_size: Some(2),
        indent_size: Some(2),
        insert_spaces: Some(true),
        ..Default::default()
    };
    let config = resolve("rust", &global, &project, &workspace);
    assert_eq!(
        (config.tab_size, config.indent_size, config.insert_spaces),
        (6, 2, false)
    );
    let other = resolve("rust", &global, &project, &Preferences::default());
    assert_eq!(
        (other.tab_size, other.indent_size, other.insert_spaces),
        (2, 2, true)
    );
    let no_project = resolve(
        "rust",
        &global,
        &Overrides::default(),
        &Preferences::default(),
    );
    assert_eq!((no_project.tab_size, no_project.indent_size), (8, 6));
    assert!(
        !resolve(
            "makefile",
            &Preferences::default(),
            &Overrides::default(),
            &Preferences::default()
        )
        .insert_spaces
    );
    let invalid = Overrides {
        tab_size: Some(0),
        indent_size: Some(usize::MAX),
        ..Default::default()
    };
    assert_eq!(
        resolve(
            "plain",
            &Preferences::default(),
            &invalid,
            &Preferences::default()
        ),
        Config::default()
    );
}
#[test]
fn tab_stops_and_literal_tabs_preserve_inline_content() {
    for width in [4, 6] {
        let config = Config {
            tab_size: width,
            ..Default::default()
        };
        for input in ["", "abc", "é\t文", "     "] {
            let n = input.chars().count();
            let (text, cursor) = run(
                input,
                n,
                n,
                config,
                "plain",
                Action::Tab { backwards: false },
            );
            let count = width - columns(input, width) % width;
            assert_eq!(text, format!("{input}{}", " ".repeat(count)));
            assert_eq!(cursor.primary.index.0, n + count);
        }
    }
    assert_eq!(
        run(
            "a",
            1,
            1,
            Config {
                insert_spaces: false,
                ..Default::default()
            },
            "plain",
            Action::Tab { backwards: false }
        )
        .0,
        "a\t"
    );
}
#[test]
fn block_indent_keeps_selection_direction_and_excludes_last_line() {
    let input = "a\n  b\nc";
    let (text, cursor) = run(
        input,
        6,
        0,
        Config::default(),
        "plain",
        Action::Tab { backwards: false },
    );
    assert_eq!(text, "    a\n      b\nc");
    assert!(cursor.primary.index < cursor.secondary.index);
    assert_eq!(cursor.secondary.index.0, 14);
    let (out, _) = run(
        &text,
        0,
        14,
        Config::default(),
        "plain",
        Action::Tab { backwards: true },
    );
    assert_eq!(out, input);
    assert_eq!(
        run(
            "  a",
            2,
            2,
            Config::default(),
            "plain",
            Action::Tab { backwards: true }
        )
        .0,
        "a"
    );
}
#[test]
fn enter_and_backspace_use_language_and_config() {
    assert_eq!(
        run(
            "    if x:",
            9,
            9,
            Config::default(),
            "python",
            Action::Enter
        )
        .0,
        "    if x:\n        "
    );
    let (text, cursor) = run("{}", 1, 1, Config::default(), "rust", Action::Enter);
    assert_eq!(text, "{\n    \n}");
    assert_eq!(cursor.primary.index.0, 6);
    for input in ["    // {", "    \"{\"", "    /* {", "    r#\"{\"#"] {
        let n = input.chars().count();
        assert_eq!(
            run(input, n, n, Config::default(), "rust", Action::Enter).0,
            format!("{input}\n    ")
        );
    }
    assert_eq!(
        run(
            "    a",
            5,
            5,
            Config {
                auto_indent: false,
                ..Default::default()
            },
            "plain",
            Action::Enter
        )
        .0,
        "    a\n"
    );
    assert_eq!(
        run(
            "      x",
            6,
            6,
            Config::default(),
            "plain",
            Action::Backspace
        )
        .0,
        "    x"
    );
    assert_eq!(
        run("aé", 2, 2, Config::default(), "plain", Action::Backspace).0,
        "a"
    );
}
#[test]
fn smart_tabs_and_multiline_strings_keep_alignment_and_language_context() {
    let config = Config {
        insert_spaces: false,
        smart_tabs: true,
        ..Default::default()
    };
    assert_eq!(
        run(
            "   ",
            3,
            3,
            config,
            "plain",
            Action::Tab { backwards: false }
        )
        .0,
        "\t"
    );
    assert_eq!(
        run("x", 1, 1, config, "plain", Action::Tab { backwards: false }).0,
        "x   "
    );
    let rust = "let s = r##\"a \" {\"##;\nfn f() {";
    let n = rust.chars().count();
    assert_eq!(
        run(rust, n, n, Config::default(), "rust", Action::Enter).0,
        format!("{rust}\n    ")
    );
    let python = "if x: # comment";
    let n = python.chars().count();
    assert_eq!(
        run(python, n, n, Config::default(), "python", Action::Enter).0,
        format!("{python}\n    ")
    );
    let crlf = "a\r\n    b";
    let n = crlf.chars().count();
    assert_eq!(
        run(crlf, n, n, Config::default(), "plain", Action::Enter).0,
        format!("{crlf}\r\n    ")
    );
}
#[test]
fn conversions_only_change_leading_whitespace_and_keep_line_endings() {
    let config = Config {
        tab_size: 6,
        ..Default::default()
    };
    let input = "\t a\tb\r\n   \tc\n";
    let (spaces, _) = run(
        input,
        0,
        0,
        config,
        "plain",
        Action::Convert { spaces: true },
    );
    assert_eq!(spaces, "       a\tb\r\n      c\n");
    let (tabs, _) = run(
        &spaces,
        0,
        0,
        config,
        "plain",
        Action::Convert { spaces: false },
    );
    assert_eq!(tabs, "\t a\tb\r\n\tc\n");
}
