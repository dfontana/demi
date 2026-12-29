use super::*;
use crate::markdown::markdown_rows;
use crate::selection::{Row, selected_text_from};
use crate::wrap::wrap_rows_indent;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

// Check the actual ink under each target (not the flattened source range).
fn linked_text(rows: &[Row], target: &str) -> String {
    let mut text = String::new();
    for row in rows {
        let mut x = 0;
        for span in &row.line.spans {
            let end = x + span.content.width();
            if row.links.iter().any(|link| {
                link.target() == target && link.columns.contains(&x) && end <= link.columns.end
            }) {
                text.push_str(&span.content);
            }
            x = end;
        }
    }
    text
}

#[test]
fn wrapped_urls_follow_glyphs_not_gutters_or_source_newlines() {
    let url = "https://github.com/dfontana/demi/pull/321?diff=split&view=files#discussion_r123";
    let source = format!("- 界 (`{url}`).\nnext/row");
    for width in [1, 4, 13, 36, 80, 160] {
        let rows = markdown_rows(&source, width, None);
        assert_eq!(linked_text(&rows, url), url, "width={width}");
        assert!(
            rows.iter()
                .flat_map(|r| &r.links)
                .all(|l| l.target() == url)
        );
        let selected = selected_text_from(&rows, (0, 0), (rows.len() - 1, usize::MAX));
        assert!(
            selected.ends_with(&format!("({url}).\nnext/row")),
            "{selected:?}"
        );
    }
    let source = "one\n\thttps://one.test/part\nrest\n\nhttp://two.test";
    for width in [1, 2, 7, 54] {
        let rows = wrap_rows_indent(Line::from(Span::raw(source)), width, Some(0));
        assert_eq!(
            selected_text_from(&rows, (0, 0), (rows.len() - 1, usize::MAX)),
            source
        );
        for url in ["https://one.test/part", "http://two.test"] {
            assert_eq!(linked_text(&rows, url), url);
        }
    }
}

#[test]
fn markdown_pairs_each_label_and_destination_even_in_wrapped_tables() {
    let a = "https://a.test/f_(g)?x=1&y=2";
    let b = "https://b.test/very/long";
    for width in [1, 7, 21, 120] {
        let source = format!("[**same**]({a})[same][b] <{a}>\n\n[b]: {b}");
        let rows = markdown_rows(&source, width, None);
        assert_eq!(linked_text(&rows, a), format!("same{a}{a}{a}"));
        assert_eq!(linked_text(&rows, b), format!("same{b}"));
        let source = format!("| A | B |\n|---|---|\n| [same]({a}) | {b} |");
        let rows = markdown_rows(&source, width, None);
        assert_eq!(linked_text(&rows, a), format!("same{a}"), "width={width}");
        assert_eq!(linked_text(&rows, b), b, "width={width}");
    }
}

#[test]
fn changing_only_an_offscreen_target_does_not_change_the_drag_snapshot() {
    let first = markdown_rows("[docs](https://a.test)", 4, None);
    let second = markdown_rows("[docs](https://b.test)", 4, None);
    assert_eq!(first[0].line, second[0].line);
    assert_eq!(first[0].copy, second[0].copy);
    assert_ne!(first[0].links, second[0].links);
}

#[test]
fn code_and_soft_breaks_belong_to_the_parsed_label_not_a_bare_url() {
    let dest = "https://dest.test/";
    let shown = "https://label.test/";
    for width in [8, 80] {
        let source = format!("[`{shown}`]({dest}) [one `two`\nthree]({dest})");
        let rows = markdown_rows(&source, width, None);
        assert!(linked_text(&rows, shown).is_empty());
        let ink = linked_text(&rows, dest).replace(' ', "");
        assert_eq!(ink, format!("{shown}{dest}onetwothree{dest}"));

        let rows = markdown_rows(&format!("`{shown}`[]({dest})"), width, None);
        assert_eq!(linked_text(&rows, dest), dest);
        assert_eq!(linked_text(&rows, shown), shown);
    }
}

#[test]
fn ambiguous_label_fragments_do_not_become_different_targets() {
    let shown = "https://label.test/";
    for target in ["https://dest.test/", "javascript:alert"] {
        for source in [
            format!("[{shown}  \ntwo]({target})"),
            format!("[`{shown}`  \ntwo]({target})"),
            format!("[![]({shown})]({target})"),
        ] {
            let rows = markdown_rows(&source, 12, None);
            assert!(linked_text(&rows, shown).is_empty(), "{source:?}");
        }
    }
}

#[test]
fn bare_boundaries_keep_balanced_delimiters_and_queries() {
    let source = "xhttps://not.test (HTTP://host/a(b)). <https://example.test?q=1&v=2#part>, [http://[::1]:8080/x]!";
    let rows = wrap_rows_indent(Line::raw(source), 130, None);
    let urls: Vec<_> = rows[0].links.iter().map(WebLink::target).collect();
    assert_eq!(
        urls,
        [
            "HTTP://host/a(b)",
            "https://example.test?q=1&v=2#part",
            "http://[::1]:8080/x"
        ]
    );
}

#[test]
fn unsafe_or_overlong_targets_are_inert_not_repaired_or_truncated() {
    for url in [
        "javascript:alert(1)",
        "file:///etc/hosts",
        "mailto:me@example.test",
        "//example.test",
        "https:///path",
        "http://",
        "https://user@host/path",
        "https://a.test/%zz",
        "https://a.test/x\x1b]8;;bad\x07",
        "https://a.test/\u{9c}",
        "https://a.test/\u{202e}",
        "https://a.test\\evil",
        "https://a.test/x y",
        &format!("https://a.test/{}", "a".repeat(2048)),
    ] {
        assert!(web_url(url).is_none(), "{url:?}");
    }
    for source in [
        "[https://lookalike.test](javascript:alert)",
        "[bad](https://a.test/x&#x1b;evil)",
        "https://a.test/\x07evil",
        "https://a.test/\u{9c}evil",
        &format!("[bad](https://a.test/{})", "a".repeat(2048)),
    ] {
        let rows = markdown_rows(source, 12, None);
        assert!(rows.iter().all(|row| row.links.is_empty()), "{source:?}");
    }
}
