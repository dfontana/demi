//! Publish-time conversion. Only the resulting bytes and fixed MIME types go
//! to the reader; it must still apply its own response policy to every payload.
mod css;
mod html;

use std::{collections::HashMap, fmt::Write, time::Duration};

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

pub(crate) struct Prepared {
    pub(crate) entry: String,
    pub(crate) files: Vec<Asset>,
    pub(crate) warnings: Vec<String>,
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
            "css" => Self::Css,
            "png" => Self::Png,
            "jpg" | "jpeg" => Self::Jpeg,
            "webp" => Self::Webp,
            _ => return None,
        })
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Html | Self::Markdown | Self::Mermaid => HTML,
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
        "artifact entry must be a selected HTML, Markdown, or Mermaid file"
    );

    let mut prepared = Prepared {
        entry: entry.to_owned(),
        files: Vec::with_capacity(files.len()),
        warnings: Vec::new(),
    };
    let mut rasters = Rasters {
        remaining: MAX_RASTERS,
        ordinal: 0,
        folded,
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
        let control = OperationControl::new().with_deadline(Duration::from_secs(1));
        let RenderOutput::Png(Some(output)) = Renderer::new()
            .render(
                RenderRequest::png(source, control, request).with_resource_policy(resource_policy),
            )
            .ok()?
        else {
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
        let mut files = vec![(
            "report.mmd".into(),
            b"flowchart LR\nStage --> Review".to_vec(),
        )];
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
