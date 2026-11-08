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

#[test]
fn shared_parser_keeps_escaped_first_definitions_across_fences() {
    let src = r#"Before [guide][a\[b\]\\c].

```text
[a\[b\]\\c]: https://code.invalid
```

After [guide][a\[b\]\\c].

> [a\[b\]\\c]: <https://first.invalid/?a=&amp;b=\<x\>> "a \"quote\""

[a\[b\]\\c]: https://second.invalid
"#;
    let parser = Parser::new_ext(src, parse_opts());
    let definitions = reference_definitions(&parser);
    let mut links = Vec::new();
    let mut code = Vec::new();
    for seg in segments(src, parser) {
        match seg {
            Seg::Md(s) => {
                let document = format!("{definitions}\n\n{s}");
                links.extend(
                    Parser::new_ext(&document, parse_opts()).filter_map(|ev| match ev {
                        Event::Start(Tag::Link {
                            dest_url, title, ..
                        }) => Some((dest_url.into_string(), title.into_string())),
                        _ => None,
                    }),
                );
            }
            Seg::Code { body, .. } => code.push(body),
        }
    }
    assert_eq!(
        links,
        vec![
            (
                "https://first.invalid/?a=&b=<x>".into(),
                "a \"quote\"".into()
            );
            2
        ]
    );
    assert_eq!(code, ["[a\\[b\\]\\\\c]: https://code.invalid\n"]);
    let rendered = rendered_text(src, 200).join("\n");
    assert_eq!(
        rendered.matches("https://first.invalid/?a=&b=<x>").count(),
        2
    );
    assert_eq!(rendered.matches("https://code.invalid").count(), 1);
    assert!(!rendered.contains("https://second.invalid"));
}

#[test]
fn segments_extract_only_top_level_fences_and_keep_source_boundaries() {
    let nested =
        "    indented\n\n> ```rust\n> quoted\n> ```\n\n- item\n\n  ~~~text\n  listed\n  ~~~\n\n";
    let src = format!("{nested}```rust extra\nlet x = 1;\n```\n\n\n~~~text\nlast\n");
    let parser = Parser::new_ext(&src, parse_opts());
    let segs = segments(&src, parser);
    assert_eq!(segs.len(), 4);
    assert!(matches!(&segs[0], Seg::Md(s) if *s == nested));
    assert!(matches!(&segs[1], Seg::Code { lang, body, closed }
        if lang == "rust" && body == "let x = 1;\n" && *closed));
    assert!(matches!(&segs[2], Seg::Md(s) if *s == "\n\n\n"));
    assert!(matches!(&segs[3], Seg::Code { lang, body, closed }
        if lang == "text" && body == "last\n" && !closed));
}

#[test]
fn segments_preserve_complete_and_streaming_fences() {
    for (src, body, closed) in [
        ("```", "", false),
        ("```rust\nlet x = 1;", "let x = 1;", false),
        ("```text\nshort\n``\n", "short\n``\n", false),
        ("~~~text\nbody\n~~~", "body\n", true),
        ("```text\nbody\n````  \n", "body\n", true),
        ("```text\n\n```\n", "\n", true),
    ] {
        let segs = segments(src, Parser::new_ext(src, parse_opts()));
        assert!(!segs.is_empty(), "{src:?}");
        // A closing fence's trailing whitespace can remain as a Markdown segment.
        assert!(
            segs[1..]
                .iter()
                .all(|seg| matches!(seg, Seg::Md(s) if s.trim().is_empty())),
            "{src:?}"
        );
        assert!(
            matches!(&segs[0], Seg::Code { body: b, closed: c, .. }
            if b == body && *c == closed),
            "{src:?}"
        );
    }
}

fn rendered_text(src: &str, width: usize) -> Vec<String> {
    markdown_gfx(src, width, None)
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
    assert!(markdown_gfx(&src, 0, None).is_empty());
    for src in ["", "\n\n", "```text\n\n\n```\n"] {
        assert!(markdown_gfx(src, 80, None).is_empty(), "{src:?}");
        assert!(markdown_gfx(src, 0, None).is_empty(), "{src:?}");
    }
}
