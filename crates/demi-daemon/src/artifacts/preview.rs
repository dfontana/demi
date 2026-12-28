//! Publish-time conversion. Only the resulting bytes and fixed MIME types go
//! to the reader; it must still apply its own response policy to every payload.
mod css;
mod html;

use std::{
    collections::HashMap,
    fmt::Write,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use merman::resources::{InputResourceLimitId, InputResourcePolicy};
use merman::svg::export::RasterSizeLimit;
use merman::{OperationControl, PngRequest, RenderOutput, RenderRequest, Renderer};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use super::store::{MAX_BUNDLE_BYTES, MAX_FILE_BYTES, MAX_FILES, valid_path};

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const PNG: &str = "image/png";
const JPEG: &str = "image/jpeg";
const WEBP: &str = "image/webp";
const MAX_TEXT: usize = 256 * 1024;
const MAX_RASTERS: usize = 8;
const MAX_RASTER_BYTES: usize = 512 * 1024;
// Cold platform font discovery may exceed the per-diagram deadline; share two
// seconds of excess elapsed-time allowance across the bundle.
const RASTER_DEADLINE: Duration = Duration::from_secs(1);
const RASTER_COLD_START_SLACK: Duration = Duration::from_secs(2);

pub(crate) struct Prepared {
    pub(crate) entry: String,
    pub(crate) files: Vec<Asset>,
    pub(crate) warnings: Vec<String>,
    pub(crate) review: Option<ReviewProjection>,
}

/// Entry-only rendition and its authoritative, edition-local target table.
/// No controller or publication authority is stored in the projection.
pub(crate) struct ReviewProjection {
    pub(crate) html: String,
    pub(crate) index: String,
}

pub(crate) struct Asset {
    pub(crate) path: String,
    pub(crate) mime: &'static str,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Html,
    Markdown,
    Mermaid,
    Text,
    Css,
    Png,
    Jpeg,
    Webp,
}

impl Kind {
    fn from_path(path: &str) -> Option<Self> {
        let (_, extension) = path.rsplit_once('.')?;
        Some(match extension.to_ascii_lowercase().as_str() {
            "html" | "htm" => Self::Html,
            "md" | "markdown" => Self::Markdown,
            "mmd" | "mermaid" => Self::Mermaid,
            "txt" => Self::Text,
            "css" => Self::Css,
            "png" => Self::Png,
            "jpg" | "jpeg" => Self::Jpeg,
            "webp" => Self::Webp,
            _ => return None,
        })
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Html | Self::Markdown | Self::Mermaid | Self::Text => HTML,
            Self::Css => CSS,
            Self::Png => PNG,
            Self::Jpeg => JPEG,
            Self::Webp => WEBP,
        }
    }

    fn image(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg | Self::Webp)
    }

    // Signature checks, not full validation or normalization of image data.
    fn image_signature(self, bytes: &[u8]) -> bool {
        match self {
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR"),
            Self::Jpeg => bytes.starts_with(b"\xff\xd8\xff"),
            Self::Webp => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            _ => false,
        }
    }
}

/// The non-entry review allowlist is independent of passive-only kinds.
pub(super) fn review_media_mime(path: &str) -> Option<&'static str> {
    let kind = Kind::from_path(path)?;
    matches!(kind, Kind::Css | Kind::Png | Kind::Jpeg | Kind::Webp).then(|| kind.mime())
}

pub(crate) fn prepare(entry: &str, files: Vec<(String, Vec<u8>)>) -> Result<Prepared> {
    ensure!(files.len() <= MAX_FILES, "artifact contains too many files");
    let mut members = HashMap::new();
    let mut folded = std::collections::HashSet::new();
    for (path, _) in &files {
        ensure!(valid_path(path), "invalid artifact path: {path}");
        ensure!(
            folded.insert(path.to_ascii_lowercase()),
            "duplicate artifact path: {path}"
        );
        let kind =
            Kind::from_path(path).with_context(|| format!("unsupported artifact file: {path}"))?;
        members.insert(path.clone(), kind);
    }
    ensure!(
        members.get(entry).is_some_and(|kind| kind.mime() == HTML),
        "artifact entry must be a selected HTML, Markdown, Mermaid, or plain text file"
    );

    let mut prepared = Prepared {
        entry: entry.to_owned(),
        files: Vec::with_capacity(files.len()),
        warnings: Vec::new(),
        review: None,
    };
    let mut rasters = Rasters {
        remaining: MAX_RASTERS,
        ordinal: 0,
        folded,
        cold_start_slack: RASTER_COLD_START_SLACK,
    };
    let mut total_bytes = 0;
    for (path, bytes) in files {
        let first_new_asset = prepared.files.len();
        let kind = members[&path];
        let mut notes = Notes::default();
        let bytes = if kind.image() {
            ensure!(
                kind.image_signature(&bytes),
                "image signature does not match artifact file: {path}"
            );
            bytes
        } else {
            ensure!(
                bytes.len() <= MAX_TEXT,
                "artifact text exceeds {MAX_TEXT} bytes: {path}"
            );
            let source = std::str::from_utf8(&bytes)
                .with_context(|| format!("artifact text is not UTF-8: {path}"))?;
            match kind {
                Kind::Css if css::passive(source) => bytes,
                Kind::Css => {
                    notes.css = true;
                    Vec::new()
                }
                Kind::Html => html::passive(source, &path, &members, &mut notes)?.into_bytes(),
                Kind::Text => {
                    ensure!(
                        !source
                            .chars()
                            .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r')),
                        "artifact plain text contains a non-text control character: {path}"
                    );
                    let text = source.replace("\r\n", "\n").replace('\r', "\n");
                    if path == entry {
                        prepared.review = html::review_text(&text);
                    }
                    let mut document = String::from(
                        "<!doctype html>\n<html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Plain text preview</title><style>main{white-space:pre-wrap;overflow-wrap:anywhere;font:1rem/1.55 monospace}</style></head><body><main>",
                    );
                    escape_into(&mut document, &text);
                    document.push_str("</main></body></html>");
                    document.into_bytes()
                }
                Kind::Markdown | Kind::Mermaid => {
                    let mut figure = |diagram: &str| {
                        let asset = rasters.render(&path, diagram);
                        if let Some(asset) = asset {
                            let file = asset.path.rsplit('/').next().unwrap();
                            let html = format!(
                                "<figure><img src=\"{file}\" alt=\"Mermaid diagram\"></figure>\n"
                            );
                            members.insert(asset.path.clone(), Kind::Png);
                            prepared.files.push(asset);
                            html
                        } else {
                            notes.diagram = true;
                            format!("<pre><code>{}</code></pre>\n", escaped(diagram))
                        }
                    };
                    let body = if kind == Kind::Markdown {
                        markdown(source, figure)
                    } else {
                        figure(source)
                    };
                    let document = format!(
                        "<title>Artifact preview</title><style>{MARKDOWN_STYLE}</style><main>{body}</main>"
                    );
                    html::passive(&document, &path, &members, &mut notes)?.into_bytes()
                }
                _ => unreachable!("image kinds handled separately"),
            }
        };
        notes.record(&path, &mut prepared.warnings);
        prepared.files.push(Asset {
            path,
            mime: kind.mime(),
            bytes,
        });
        ensure!(
            prepared.files.len() <= MAX_FILES,
            "prepared artifact contains too many files"
        );
        for asset in &prepared.files[first_new_asset..] {
            ensure!(
                asset.bytes.len() <= MAX_FILE_BYTES,
                "prepared artifact file is too large: {}",
                asset.path
            );
            total_bytes += asset.bytes.len();
            ensure!(
                total_bytes <= MAX_BUNDLE_BYTES,
                "prepared artifact is too large"
            );
        }
    }
    if members[entry] != Kind::Text {
        let document = prepared
            .files
            .iter()
            .find(|asset| asset.path == entry)
            .unwrap();
        let source = std::str::from_utf8(&document.bytes).expect("prepared HTML is UTF-8");
        prepared.review = html::review(source, entry, &members, &prepared.files);
    }
    Ok(prepared)
}

const MARKDOWN_STYLE: &str = "body { max-width: 72ch; margin: 2rem auto; padding: 0 1rem; font: 1rem/1.55 system-ui, sans-serif; } img { max-width: 100%; height: auto; } pre { overflow: auto; background: #f2f4f6; padding: 1rem; } td, th { padding: .35rem .6rem; border-bottom: 1px solid #ccc; }";

fn markdown(source: &str, mut figure: impl FnMut(&str) -> String) -> String {
    let mut parser = Parser::new_ext(
        source,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH,
    );
    let mut events = Vec::new();
    while let Some(event) = parser.next() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info)))
                if info.trim().eq_ignore_ascii_case("mermaid") =>
            {
                let mut diagram = String::new();
                for event in parser.by_ref() {
                    match event {
                        Event::End(TagEnd::CodeBlock) => break,
                        Event::Text(text) => diagram.push_str(&text),
                        _ => {}
                    }
                }
                events.push(Event::Html(figure(&diagram).into()));
            }
            Event::Html(text) | Event::InlineHtml(text) => events.push(Event::Text(text)),
            _ => events.push(event),
        }
    }
    let mut out = String::new();
    pulldown_cmark::html::push_html(&mut out, events.into_iter());
    out
}

struct Rasters {
    remaining: usize,
    ordinal: usize,
    folded: std::collections::HashSet<String>,
    cold_start_slack: Duration,
}

impl Rasters {
    fn render(&mut self, page: &str, source: &str) -> Option<Asset> {
        let family = source
            .lines()
            .find(|line| !line.trim().is_empty())?
            .split_whitespace()
            .next()?;
        if self.remaining == 0 || source.len() > 4096 || source.lines().count() > 48
            || !matches!(family, "flowchart" | "graph" | "sequenceDiagram")
            // Exclude front matter/directives, HTML labels, inline assets,
            // and config/style/click statements outside the simple subset.
            || source.contains(['<', '@', '`', '%', ';'])
            || source.split(|c: char| !c.is_alphanumeric()).any(|word| {
                matches!(word, "click" | "href" | "link" | "links" | "classDef" | "style" | "linkStyle")
            })
        {
            return None;
        }
        self.remaining -= 1;
        let path = loop {
            self.ordinal += 1;
            let file = format!("demi-diagram-{}.png", self.ordinal);
            let candidate = page
                .rsplit_once('/')
                .map_or_else(|| file.clone(), |(dir, _)| format!("{dir}/{file}"));
            if !valid_path(&candidate) {
                return None;
            }
            if self.folded.insert(candidate.to_ascii_lowercase()) {
                break candidate;
            }
        };
        let mut request = PngRequest {
            svg: Default::default(),
            options: merman::svg::export::RasterOptions::default()
                .with_size_limit(RasterSizeLimit::max_side_length(1280)),
        };
        request.options.background = Some("white".into());
        let resource_policy = InputResourcePolicy::default()
            .with_limit(InputResourceLimitId::MaxModelItems, 128)
            .ok()?
            .with_limit(InputResourceLimitId::MaxModelNestingDepth, 12)
            .ok()?;
        let started = Instant::now();
        let control = OperationControl::new()
            .with_deadline(RASTER_DEADLINE.saturating_add(self.cold_start_slack));
        let rendered = Renderer::new().render(
            RenderRequest::png(source, control, request).with_resource_policy(resource_policy),
        );
        self.cold_start_slack = self
            .cold_start_slack
            .saturating_sub(started.elapsed().saturating_sub(RASTER_DEADLINE));
        let RenderOutput::Png(Some(output)) = rendered.ok()? else {
            return None;
        };
        (output.bytes.len() <= MAX_RASTER_BYTES).then_some(Asset {
            path,
            mime: PNG,
            bytes: output.bytes,
        })
    }
}

#[derive(Default)]
struct Notes {
    script: bool,
    html: bool,
    css: bool,
    reference: bool,
    diagram: bool,
}

impl Notes {
    fn record(&self, path: &str, warnings: &mut Vec<String>) {
        for (present, message) in [
            (self.script, "scripts omitted"),
            (self.html, "unsupported HTML elements or attributes omitted"),
            (self.css, "CSS outside the passive styling subset omitted"),
            (
                self.reference,
                "non-bundle or incompatible references disabled",
            ),
            (self.diagram, "Mermaid preview unavailable; showing source"),
        ] {
            if present {
                warnings.push(format!("{path}: {message}"));
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Reference {
    Page,
    Image,
    Style,
}

fn member_url(
    raw: &str,
    page: &str,
    members: &HashMap<String, Kind>,
    usage: Reference,
) -> Option<String> {
    let (path, fragment) = raw
        .split_once('#')
        .map_or((raw, None), |(p, f)| (p, Some(f)));
    if let Some(f) = fragment
        && (!matches!(usage, Reference::Page)
            || !f
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')))
    {
        return None;
    }
    if path.is_empty() {
        return fragment.map(|f| format!("#{f}"));
    }
    let (dir, target) = member_parts(path, page)?;
    let kind = *members.get(&target.join("/"))?;
    if !match usage {
        Reference::Page => kind.mime() == HTML || kind.image(),
        Reference::Image => kind.image(),
        Reference::Style => kind == Kind::Css,
    } {
        return None;
    }
    let (_, target_dir) = target.split_last()?;
    let common = dir
        .iter()
        .zip(target_dir)
        .take_while(|(a, b)| a == b)
        .count();
    let mut relative = "../".repeat(dir.len() - common);
    relative.push_str(&target[common..].join("/"));
    if let Some(f) = fragment {
        write!(relative, "#{f}").unwrap();
    }
    Some(relative)
}

fn member_parts<'a>(path: &'a str, page: &'a str) -> Option<(Vec<&'a str>, Vec<&'a str>)> {
    let dir: Vec<_> = page
        .rsplit_once('/')
        .map_or_else(Vec::new, |(dir, _)| dir.split('/').collect());
    let mut target = dir.clone();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." => {
                target.pop()?;
            }
            _ if valid_path(part) => target.push(part),
            _ => return None,
        }
    }
    Some((dir, target))
}

fn escape_into(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

fn escaped(text: &str) -> String {
    let mut out = String::new();
    escape_into(&mut out, text);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish(entry: &str, files: &[(&str, &str)]) -> Prepared {
        prepare(
            entry,
            files
                .iter()
                .map(|(p, s)| ((*p).to_owned(), s.as_bytes().to_vec()))
                .collect(),
        )
        .unwrap()
    }

    fn contents<'a>(bundle: &'a Prepared, path: &str) -> &'a str {
        std::str::from_utf8(&bundle.files.iter().find(|f| f.path == path).unwrap().bytes).unwrap()
    }

    fn targets(bundle: &Prepared) -> Vec<serde_json::Value> {
        serde_json::from_str(&bundle.review.as_ref().unwrap().index).unwrap()
    }

    #[test]
    fn review_uses_its_own_markers_without_changing_read_navigation() {
        use sha2::{Digest, Sha256};

        let html = r##"<link rel="stylesheet" href="../theme.css">
          <div class="grid"><section><h2 id="same">Scope</h2>
          <p id="same" data-demi-node="800">A😀 <em>bold &amp; literal</em> <a href="#same">jump</a> <a href="page.txt">text</a></p>
          <figure><img src="../chart.png" alt="Supplied label"><figcaption>Chart caption</figcaption></figure>
          <img src="../chart.png" alt="Loose figure"><table><tr><td><p>Cell text</p></td><td> </td></tr></table>
          <div>Unstructured box</div><script>alert(1)</script></section></div>"##;
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
        let bundle = prepare(
            "pages/report.html",
            vec![
                ("pages/report.html".into(), html.as_bytes().to_vec()),
                ("pages/page.txt".into(), b"text".to_vec()),
                ("theme.css".into(), b".grid { display: grid; }".to_vec()),
                ("chart.png".into(), png.to_vec()),
            ],
        )
        .unwrap();
        let read = contents(&bundle, "pages/report.html");
        assert!(read.contains(r##"href="#same""##) && read.contains(r#"href="page.txt""#));
        assert!(read.contains(r#"<link rel="stylesheet" href="../theme.css">"#));
        assert!(!read.contains("data-demi-node") && !read.contains("data-demi-style"));
        let review = &bundle.review.as_ref().unwrap().html;
        assert!(review.ends_with("</body></html>"));
        assert!(review.contains(r#"<link rel="stylesheet" data-demi-style="../theme.css">"#));
        assert!(review.contains(r#"src="../chart.png""#));
        assert!(!review.contains("href="));
        assert!(review.contains("<a>jump</a> <a>text</a>"));
        for stripped in [
            "<script",
            "alert(1)",
            "href=\"#",
            "href=\"page.txt",
            "=\"800\"",
        ] {
            assert!(!review.contains(stripped));
        }

        let nodes = targets(&bundle);
        assert_eq!(nodes.len(), 7);
        assert_eq!(nodes[0]["kind"], "section");
        assert_eq!(nodes[0]["text"], "Scope");
        assert!(nodes[0]["parent"].is_null());
        assert_eq!(nodes[1]["tag"], "h2");
        assert_eq!(nodes[2]["text"], "A😀 bold & literal jump text");
        assert_eq!(nodes[2]["heading"], "Scope");
        assert_eq!(nodes[2]["parent"], 1);
        assert_eq!(nodes[3]["text"], "Chart caption");
        assert_eq!(nodes[3]["digest"], format!("{:x}", Sha256::digest(png)));
        assert_eq!(nodes[4]["tag"], "img");
        assert_eq!(nodes[4]["kind"], "figure");
        assert_eq!(nodes[4]["ordinal"], 2);
        assert_eq!(nodes[5]["kind"], "cell");
        assert_eq!(nodes[6]["parent"], 6);
        for (index, record) in nodes.iter().enumerate() {
            let id = index + 1;
            assert_eq!(record["id"], id);
            let marker = format!(
                "<{} data-demi-node=\"{id}\"",
                record["tag"].as_str().unwrap()
            );
            assert_eq!(review.matches(&marker).count(), 1);
        }
    }

    #[test]
    fn review_stylesheet_activation_only_marks_checked_links_in_document_order() {
        let source = r#"<link rel="stylesheet" href="./a.css" data-demi-style="https://ignored.example/">
            <link rel="stylesheet" data-demi-style="b.css">
            <link rel="stylesheet" href="https://ignored.example/stylesheet.css">
            <style>p { color: green; }</style>
            <link rel="stylesheet" href="b.css"><p>Report</p>"#;
        let bundle = publish(
            "report.html",
            &[
                ("report.html", source),
                ("a.css", "p {color:red}"),
                ("b.css", "p {color:blue}"),
            ],
        );
        let review = &bundle.review.as_ref().unwrap().html;
        let a = review
            .find(r#"<link rel="stylesheet" data-demi-style="a.css">"#)
            .unwrap();
        let b = review
            .find(r#"<link rel="stylesheet" data-demi-style="b.css">"#)
            .unwrap();
        let inline = review.find("<style>p { color: green; }</style>").unwrap();
        assert!(a < inline && inline < b);
        assert_eq!(review.matches("<link ").count(), 2);
        assert!(!review.contains("href=") && !review.contains("ignored.example"));
        assert!(!contents(&bundle, "report.html").contains("data-demi-style"));
    }

    #[test]
    fn author_pointer_transparency_keeps_outline_but_disables_rendered_hits() {
        for html in [
            r#"<div style="pointer-events:none">Cover</div><p>Reference</p>"#,
            r#"<style>@media (width > 2px) { .cover { POINTER-\65 vents: var(--mode); } }</style><p>Reference</p>"#,
            r#"<link rel="stylesheet" href="../theme.css"><p>Reference</p>"#,
        ] {
            let bundle = publish(
                "pages/report.html",
                &[
                    ("pages/report.html", html),
                    ("theme.css", r".cover { p\6f inter-events:none }"),
                ],
            );
            assert!(bundle.warnings.is_empty());
            assert!(!contents(&bundle, "pages/report.html").contains("data-demi-outline-only"));
            assert!(
                bundle
                    .review
                    .as_ref()
                    .unwrap()
                    .html
                    .contains("<html data-demi-outline-only>")
            );
            assert_eq!(targets(&bundle)[0]["text"], "Reference");
        }
        let bundle = publish(
            "report.html",
            &[
                (
                    "report.html",
                    r#"<html data-demi-outline-only><style>p::before{content:"pointer-events";}</style><p>Reference</p></html>"#,
                ),
                ("unreferenced.css", ".cover { pointer-events:none }"),
            ],
        );
        assert!(
            !bundle
                .review
                .as_ref()
                .unwrap()
                .html
                .contains("data-demi-outline-only")
        );
        assert_eq!(targets(&bundle)[0]["text"], "Reference");
    }

    #[test]
    fn carry_evidence_covers_the_prepared_target_but_not_its_siblings_or_number() {
        for (page, first, second) in [
            (
                "review.md",
                "# Scope\n\nOther\n\nKeep *this*.\n",
                "# Scope\n\nNew\n\nChanged\n\nKeep *this*.\n",
            ),
            (
                "review.html",
                "<section><h1>Scope</h1><p>Other</p><p>Keep <em>this</em>.</p></section>",
                "<section><h1>Scope</h1><p>New</p><p>Changed</p><p>Keep <em>this</em>.</p></section>",
            ),
        ] {
            let before = targets(&publish(page, &[(page, first)]));
            let after = targets(&publish(page, &[(page, second)]));
            let old = before.last().unwrap();
            let new = after.last().unwrap();
            assert_eq!(old["text"], "Keep this.");
            assert_ne!(old["id"], new["id"]);
            assert_eq!(old["shape"].as_str().unwrap().len(), 43);
            assert_eq!(old["shape"], new["shape"]);
            // A comment on the section itself is a different case.
            assert_eq!(before[0]["text"], after[0]["text"]);
            assert_ne!(before[0]["shape"], after[0]["shape"]);
        }

        let shape = |body: &str| {
            let rows = targets(&publish("page.html", &[("page.html", body)]));
            let last = rows.last().unwrap();
            assert_eq!(last["text"], "Keep this.");
            last["shape"].clone()
        };
        let original = shape(r##"<h2>Scope</h2><p><a href="#a">Keep this.</a></p>"##);
        for changed in [
            r##"<h2>Scope</h2><p><a href="#b">Keep this.</a></p>"##,
            r##"<h2>Scope</h2><p><a href="#a">Keep <em>this</em>.</a></p>"##,
            r##"<h2>Other</h2><p><a href="#a">Keep this.</a></p>"##,
            r##"<h2>Scope</h2><p style="display:none"><a href="#a">Keep this.</a></p>"##,
        ] {
            assert_ne!(original, shape(changed), "{changed}");
        }
    }

    #[test]
    fn carry_evidence_yields_to_the_existing_comment_index_budget() {
        let source = format!("<p>{}</p>", "x".repeat(150)).repeat(950);
        let rows = targets(&publish("report.html", &[("report.html", &source)]));
        assert_eq!(rows.len(), 950);
        assert!(rows.iter().all(|row| row.get("shape").is_none()));
    }

    #[test]
    fn markdown_review_sections_close_at_peers_and_higher_headings() {
        let bundle = publish(
            "report.md",
            &[(
                "report.md",
                concat!(
                    "# Repeat\n\nOuter\n\n## Repeat\n\nInner\n\n## Peer\n\nNext\n\n",
                    "# Last\n\nFinal\n\n```mermaid\npie\n  title fallback\n```\n",
                ),
            )],
        );
        assert!(!contents(&bundle, "report.md").contains("<section"));
        let nodes = targets(&bundle);
        for (label, parent) in [("Outer", 1), ("Inner", 4), ("Next", 7), ("Final", 10)] {
            let record = nodes.iter().find(|record| record["text"] == label).unwrap();
            assert_eq!(record["parent"], parent);
        }
        assert_eq!(nodes[3]["parent"], 1);
        assert_eq!(nodes[6]["parent"], 1);
        assert!(nodes[9]["parent"].is_null());
        let code = nodes.last().unwrap();
        assert_eq!(code["kind"], "code");
        assert_eq!(code["text"], "pie\n  title fallback\n");
        assert_eq!(code["parent"], 10);
    }

    #[test]
    fn plain_text_preserves_literal_text_and_logical_lines_including_blanks() {
        let source = "<script>not active</script>\r\n\r\t😀 <b>& no markup\n";
        let bundle = publish("report.txt", &[("report.txt", source)]);
        assert_eq!(bundle.files[0].mime, HTML);
        let read = contents(&bundle, "report.txt");
        assert!(!read.contains("<script>"));
        assert!(!read.contains("data-demi-node"));
        assert!(read.contains("&lt;/script&gt;\n\n\t😀 &lt;b&gt;&amp; no markup\n"));
        let review = &bundle.review.as_ref().unwrap().html;
        assert!(!review.contains("<script>"));
        assert!(review.contains("<span data-demi-node=\"2\" data-demi-line=\"2\"></span>"));
        assert!(review.contains("<span data-demi-node=\"3\" data-demi-line=\"3\">\t😀 "));
        let nodes = targets(&bundle);
        assert_eq!(nodes.len(), 4);
        assert_eq!(nodes[1]["text"], "");
        assert_eq!(nodes[2]["text"], "\t😀 <b>& no markup");
        assert_eq!(
            &nodes[2]["text"]
                .as_str()
                .unwrap()
                .encode_utf16()
                .collect::<Vec<_>>()[1..3],
            &[0xd83d, 0xde00]
        );
        assert_eq!(nodes[3]["text"], "");
        for (index, record) in nodes.iter().enumerate() {
            assert_eq!(record["kind"], "line");
            assert_eq!(record["line"], index + 1);
            assert!(record["parent"].is_null());
        }
    }

    #[test]
    fn invalid_or_oversize_plain_text_is_rejected() {
        for bytes in [
            vec![0xff],
            b"content\0".to_vec(),
            b"terminal\x1b".to_vec(),
            b"DEL\x7f".to_vec(),
            "C1\u{009f}".as_bytes().to_vec(),
            vec![b'a'; MAX_TEXT + 1],
        ] {
            assert!(prepare("test.txt", vec![("test.txt".into(), bytes)]).is_err());
        }
        assert!(prepare("test.log", vec![("test.log".into(), b"text".to_vec())]).is_err());
    }

    #[test]
    fn overflowing_review_budgets_keep_the_entire_read_entry() {
        for html in [
            "<p>x</p>".repeat(1025),
            format!("<p>{}</p>", "x".repeat(8193)),
            format!("<p>{}</p>", "\"".repeat(5000)).repeat(30),
        ] {
            let bundle = publish("report.html", &[("report.html", &html)]);
            assert!(bundle.review.is_none());
            assert!(contents(&bundle, "report.html").ends_with("</p></body></html>"));
        }
        let lines = "\n".repeat(1024);
        let bundle = publish("report.txt", &[("report.txt", &lines)]);
        assert!(bundle.review.is_none());
        assert!(contents(&bundle, "report.txt").contains(&lines));
    }

    #[test]
    fn html_keeps_local_navigation_and_passive_styles() {
        let report = r##"<html lang="en"><head><title>Release</title>
            <link rel="stylesheet" href="../theme.css">
            <style>@media (max-width: 800px) { .card { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); } }</style>
            </head><body><main><section class="card" style="color: var(--ink)">
            <h1 id="intro">Release notes</h1><a href="./next.md#top">Next</a><a href="#intro">Intro</a>
            </section></main></body></html>"##;
        let bundle = publish(
            "pages/start.html",
            &[
                ("pages/start.html", report),
                ("pages/next.md", "# Next"),
                ("theme.css", ":root { --ink: #222; } "),
            ],
        );
        assert!(bundle.warnings.is_empty(), "{:?}", bundle.warnings);
        let html = contents(&bundle, "pages/start.html");
        assert!(html.contains(r#"href="../theme.css""#));
        assert!(html.contains(r#"href="next.md#top""#));
        assert!(html.contains(r##"href="#intro""##));
        assert!(html.contains(r#"style="color: var(--ink)""#));
        assert!(html.contains("@media (max-width: 800px)"));
        assert!(contents(&bundle, "theme.css").contains("--ink"));
    }

    #[test]
    fn html_omits_active_content_and_unselected_references() {
        let report = r#"<link rel="preload" href="theme.css">
            <script src="app.js">console.log('report loaded')</script>
            <form><label>Search <input name="keyword"></label></form>
            <p><a href="https://example.org/report" target="_blank">Citation</a>
            <a href="missing.html">Missing page</a><img alt="Map" src="map.png"></p>"#;
        let bundle = publish("report.html", &[("report.html", report)]);
        let html = contents(&bundle, "report.html");
        for stripped in [
            "<script",
            "console.log",
            "<form",
            "<input",
            "href=",
            "src=",
            "target=",
        ] {
            assert!(!html.contains(stripped), "kept {stripped}");
        }
        assert!(html.contains("Citation") && html.contains(r#"alt="Map""#));
        assert!(
            bundle
                .warnings
                .iter()
                .any(|warning| warning.contains("scripts omitted"))
        );
        assert!(
            bundle
                .warnings
                .iter()
                .any(|warning| warning.contains("references disabled"))
        );
    }

    #[test]
    fn markdown_escapes_html_and_keeps_regular_markup() {
        let bundle = publish(
            "report.md",
            &[(
                "report.md",
                "# Release\n\nHello *team* and <b>reviewers</b>. [Citation](https://example.org/report).\n\n<div>Raw block</div>",
            )],
        );
        let body = contents(&bundle, "report.md");
        assert!(body.contains("<h1>Release</h1>"));
        assert!(body.contains("<em>team</em>"));
        assert!(body.contains("&lt;b&gt;reviewers&lt;/b&gt;"));
        assert!(body.contains("&lt;div&gt;Raw block&lt;/div&gt;"));
        assert!(body.contains("<a>Citation</a>"));
        assert_eq!(bundle.entry, "report.md");
        assert_eq!(bundle.files[0].mime, HTML);
    }

    #[test]
    fn supported_diagrams_render_to_bundle_png() {
        let bundle = publish(
            "pages/report.md",
            &[
                (
                    "pages/report.md",
                    "# Build\n\n```mermaid\nflowchart LR\n  Stage --> Review\n```",
                ),
                ("sequence.mmd", "sequenceDiagram\nAlice->>Bob: Review ready"),
            ],
        );
        assert!(bundle.warnings.is_empty(), "{:?}", bundle.warnings);
        assert!(contents(&bundle, "pages/report.md").contains(r#"src="demi-diagram-1.png""#));
        assert!(contents(&bundle, "sequence.mmd").contains(r#"src="demi-diagram-2.png""#));
        let images: Vec<_> = bundle.files.iter().filter(|f| f.mime == PNG).collect();
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].path, "pages/demi-diagram-1.png");
        let nodes = targets(&bundle);
        let figure = nodes
            .iter()
            .find(|record| record["kind"] == "figure")
            .unwrap();
        assert_eq!(figure["text"], "Mermaid diagram");
        assert_eq!(figure["heading"], "Build");
        assert_eq!(figure["digest"].as_str().unwrap().len(), 64);
        assert_eq!(
            bundle
                .review
                .as_ref()
                .unwrap()
                .html
                .matches("data-demi-node=")
                .count(),
            3
        );
        for image in images {
            assert!(Kind::Png.image_signature(&image.bytes));
            assert!(image.bytes.len() <= MAX_RASTER_BYTES);
            for start in [16, 20] {
                let dimension =
                    u32::from_be_bytes(image.bytes[start..start + 4].try_into().unwrap());
                assert!((1..=1280).contains(&dimension));
            }
        }
    }

    #[test]
    fn unsupported_diagram_shows_source_with_warning() {
        let bundle = publish(
            "release.mmd",
            &[("release.mmd", "pie\n  title Work & review\n  \"Ready\": 20")],
        );
        let body = contents(&bundle, "release.mmd");
        assert!(body.contains("<pre><code>pie\n  title Work &amp; review"));
        assert_eq!(bundle.files.len(), 1);
        assert_eq!(
            bundle.warnings,
            ["release.mmd: Mermaid preview unavailable; showing source"]
        );
    }

    #[test]
    fn css_only_styles_are_served_and_non_passive_blocks_are_omitted() {
        let bundle = publish(
            "report.html",
            &[
                (
                    "report.html",
                    r#"<link rel="stylesheet" href="print.css"><style>@import 'print.css';</style><p style="background-image: url('badge.png')">Label</p>"#,
                ),
                ("print.css", "@import 'theme.css';"),
            ],
        );
        let body = contents(&bundle, "report.html");
        assert!(!body.contains("@import") && !body.contains("background-image"));
        assert_eq!(contents(&bundle, "print.css"), "");
        assert_eq!(bundle.warnings.len(), 2);
    }

    #[test]
    fn generated_pngs_count_towards_the_prepared_bundle_limit() {
        const DIAGRAM: &str = "flowchart LR\nStage --> Review";
        // First-use font discovery is process-global. Warm it outside the
        // bundle budget so this test measures accounting, not cold startup.
        {
            let warmup = Renderer::new()
                .render(RenderRequest::png(
                    DIAGRAM,
                    OperationControl::new(),
                    PngRequest {
                        svg: Default::default(),
                        options: Default::default(),
                    },
                ))
                .expect("render accounting fixture to warm system fonts");
            let RenderOutput::Png(Some(image)) = warmup else {
                panic!("warm-up did not produce a PNG");
            };
            assert!(Kind::Png.image_signature(&image.bytes));
        } // Drop the warm-up output; prepare must generate and count its own.

        let mut files = vec![("report.mmd".into(), DIAGRAM.as_bytes().to_vec())];
        files.extend((1..MAX_FILES).map(|i| (format!("sheet-{i}.css"), Vec::new())));
        let result = prepare("report.mmd", files);
        assert!(
            matches!(result, Err(e) if e.to_string() == "prepared artifact contains too many files")
        );
    }

    #[test]
    fn unsupported_assets_and_non_document_entries_are_rejected() {
        assert!(prepare("theme.css", vec![("theme.css".into(), Vec::new())]).is_err());
        assert!(
            prepare(
                "x.html",
                vec![("x.html".into(), vec![]), ("app.js".into(), vec![])]
            )
            .is_err()
        );
        assert!(
            prepare(
                "x.html",
                vec![
                    ("x.html".into(), vec![]),
                    ("banner.png".into(), b"not an image".to_vec())
                ]
            )
            .is_err()
        );
        assert!(prepare("x.html", vec![("x.html".into(), vec![0xff])]).is_err());
    }
}
