use super::*;
use libghostty_vt::TerminalOptions;

fn terminal_showing(text: &str) -> Terminal<'static, 'static> {
    let mut terminal = Terminal::new(TerminalOptions {
        cols: 60,
        rows: 4,
        max_scrollback: 100,
    })
    .expect("expected a terminal");
    terminal.vt_write(text.as_bytes());
    terminal
}

/// The whole way through: a URL printed by a program, read back off the real grid.
#[test]
fn a_url_printed_to_the_grid_is_found_under_the_pointer() {
    let terminal = terminal_showing("go to https://example.com/docs for more");

    let link = link_at(&terminal, 60, 10, 0).expect("expected a link");
    assert_eq!(link.url, "https://example.com/docs");
    assert_eq!(link.row, 0);
    assert_eq!(link.columns, 6..30);

    assert!(link_at(&terminal, 60, 2, 0).is_none(), "before the url");
    assert!(link_at(&terminal, 60, 40, 0).is_none(), "after it");
    assert!(link_at(&terminal, 60, 10, 1).is_none(), "a blank row");
}

/// An OSC 8 link says where it points regardless of what it shows, so the cells it
/// covers have to come from the escape rather than from the text.
#[test]
fn an_osc_8_link_is_found_by_the_uri_it_carries() {
    let terminal =
        terminal_showing("see \x1b]8;;https://example.com/deep\x1b\\click here\x1b]8;;\x1b\\ ok");

    let link = link_at(&terminal, 60, 6, 0).expect("expected a link");
    assert_eq!(link.url, "https://example.com/deep");
    assert_eq!(
        link.columns,
        4..14,
        "the link covers exactly the cells between the escapes"
    );
    assert!(link_at(&terminal, 60, 1, 0).is_none(), "outside the escape");
}

#[test]
fn a_column_past_the_end_of_the_grid_has_no_link() {
    let terminal = terminal_showing("https://example.com");

    assert!(link_at(&terminal, 60, 60, 0).is_none());
}

fn row(text: &str) -> Vec<char> {
    text.chars().collect()
}

#[test]
fn a_url_is_found_from_any_cell_it_covers() {
    let line = row("see https://example.com/x now");
    let span = find_url(&line, 4).expect("the first character of it");

    assert_eq!(
        line[span.clone()].iter().collect::<String>(),
        "https://example.com/x"
    );
    assert_eq!(find_url(&line, 10), Some(span.clone()), "from the middle");
    assert_eq!(
        find_url(&line, span.end - 1),
        Some(span),
        "from the last one"
    );
}

#[test]
fn a_cell_outside_the_url_has_no_link() {
    let line = row("see https://example.com now");
    assert!(find_url(&line, 0).is_none(), "before it");
    assert!(find_url(&line, 25).is_none(), "after it");
}

#[test]
fn punctuation_a_sentence_put_there_is_not_part_of_the_link() {
    let line = row("read https://example.com/page.");
    let span = find_url(&line, 10).expect("a url");

    assert_eq!(
        line[span].iter().collect::<String>(),
        "https://example.com/page"
    );
}

#[test]
fn a_bracketed_url_keeps_its_own_path_but_not_the_bracket() {
    let line = row("(https://example.com/a(b))");
    let span = find_url(&line, 5).expect("a url");

    assert_eq!(
        line[span].iter().collect::<String>(),
        "https://example.com/a(b"
    );
}

#[test]
fn a_row_with_no_scheme_has_no_link() {
    assert!(find_url(&row("example.com is not a link"), 2).is_none());
    assert!(find_url(&row("           "), 4).is_none());
}

/// A row that ends mid-URL still yields what is there, rather than running off the end.
#[test]
fn a_url_running_to_the_edge_of_the_row_is_still_found() {
    let line = row("https://example.com/very/long");
    let span = find_url(&line, 28).expect("a url");

    assert_eq!(span, 0..line.len());
}

#[test]
fn the_second_url_on_a_row_is_found_too() {
    let line = row("http://one.example http://two.example");
    let span = find_url(&line, 25).expect("a url");

    assert_eq!(line[span].iter().collect::<String>(), "http://two.example");
}
