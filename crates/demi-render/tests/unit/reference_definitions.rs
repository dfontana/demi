use super::*;
use std::collections::BTreeMap;

#[test]
fn resolved_definitions_roundtrip_labels_destinations_and_titles() {
    let ascii: String = (1..=127).map(|c| format!("&#{c};")).collect();
    for src in [
        r#"> [a\[b\]\\c]: <https://example.invalid/\<x\>\\?a=&amp;b=&#32;&quot;>
>   "a \"quote\" &amp; &#92;
> second"
"#
        .to_string(),
        "- [a&amp;b]: <&#10;&#13;&#9;> 'single \\'quoted\\' title'\n".to_string(),
        r#"> [MiXeD
> Label]: https://first.invalid (a \(b\) title)

[mixed label]: https://second.invalid
"#
        .to_string(),
        "[empty]: <> \"\"\n[plain]: /relative\n".to_string(),
        // Every ASCII value, punctuation and Unicode, including entity-looking text.
        format!("[punctuation]: <{ascii}> \"{ascii}\"\n"),
        format!("[{}]: <世界> \"👩‍💻 é\"\n", "a".repeat(999)),
    ] {
        let definitions = |text: &str| {
            Parser::new_ext(text, parse_opts())
                .reference_definitions()
                .iter()
                .map(|(label, def)| {
                    (
                        label.to_string(),
                        (
                            def.dest.to_string(),
                            def.title.as_ref().map(ToString::to_string),
                        ),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        };
        let oracle = definitions(&src);
        assert!(!oracle.is_empty(), "bad test source: {src:?}");
        let serialized = reference_definitions(&Parser::new_ext(&src, parse_opts()));
        assert_eq!(
            definitions(&serialized),
            oracle,
            "{src:?} => {serialized:?}"
        );
        assert_eq!(
            Parser::new_ext(&serialized, parse_opts()).count(),
            0,
            "phantom content: {serialized:?}"
        );
    }
}

fn rendered_text(src: &str, width: usize) -> Vec<String> {
    markdown_rows(src, width, None)
        .into_iter()
        .map(|line| {
            line.line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

#[test]
fn trimming_keeps_internal_blanks_and_one_separator_between_nonempty_segments() {
    let blanks = "\n".repeat(128);
    let src = format!(
        "\n\nBefore\n\n```text\n{blanks}first\n\nlast\n{blanks}```\n\n\n```text\n{blanks}```\n\n\nAfter\n\n"
    );
    assert_eq!(
        rendered_text(&src, 80),
        ["Before", "", "first", "", "last", "", "After"]
    );
    for src in ["", "\n\n", "```text\n\n\n```\n"] {
        assert!(markdown_rows(src, 80, None).is_empty(), "{src:?}");
    }
}
