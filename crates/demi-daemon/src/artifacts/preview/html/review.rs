//! Derive the review index from the re-parsed passive page, not the source.
//! IDs are allocated in tree order and emitted only by our writer. An index
//! over budget is unavailable as a whole; it cannot silently omit records.
use std::{cell::RefCell, collections::HashMap, fmt::Write};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use html5ever::{QualName, local_name, ns};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Handle, Node, NodeOrText, Tree, TreeSink, attr};
use crate::artifacts::preview::{
    Asset, MAX_FILE_BYTES, ReviewProjection, escape_into, member_parts,
};

const MAX_RECORDS: usize = 1024;
const MAX_INDEX_BYTES: usize = 256 * 1024;
const MAX_RECORD_TEXT_BYTES: usize = 8 * 1024;

#[derive(Serialize)]
struct Record<'a> {
    id: usize,
    tag: &'a str,
    kind: &'static str,
    text: &'a str,
    parent: Option<usize>,
    ordinal: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    heading: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<&'a str>,
}

struct Table {
    json: String,
    count: usize,
    ordinals: HashMap<&'static str, usize>,
}

impl Table {
    fn new() -> Self {
        Self {
            json: "[".into(),
            count: 0,
            ordinals: HashMap::new(),
        }
    }

    fn push(&mut self, mut record: Record<'_>) -> Option<usize> {
        if self.count == MAX_RECORDS || record.text.len() > MAX_RECORD_TEXT_BYTES {
            return None;
        }
        self.count += 1;
        let ordinal = self.ordinals.entry(record.kind).or_default();
        *ordinal += 1;
        record.id = self.count;
        record.ordinal = *ordinal;
        let json = serde_json::to_string(&record).ok()?;
        // Account for the comma (if needed) and closing bracket.
        if self.json.len() + json.len() + usize::from(self.count > 1) + 1 > MAX_INDEX_BYTES {
            return None;
        }
        if self.count > 1 {
            self.json.push(',');
        }
        self.json.push_str(&json);
        Some(record.id)
    }

    fn finish(mut self) -> String {
        self.json.push(']');
        self.json
    }
}

pub(super) fn projection(html: String, index: String) -> Option<ReviewProjection> {
    (html.len() <= MAX_FILE_BYTES && html.ends_with("</body></html>"))
        .then_some(ReviewProjection { html, index })
}

pub(in super::super) fn review_text(source: &str) -> Option<ReviewProjection> {
    let mut table = Table::new();
    // The gutter belongs to this generated page; its digits are CSS content,
    // never part of the line's DOM text or canonical UTF-16 offsets.
    let mut html = String::from(concat!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">",
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
        "<title>Plain text review</title><style>",
        "main{font:1rem/1.55 monospace;counter-reset:line}",
        "main>span{display:block;position:relative;min-height:1.55em;padding-inline-start:7ch;",
        "white-space:pre-wrap;overflow-wrap:anywhere;counter-increment:line}",
        "main>span::before{content:counter(line);position:absolute;inset-inline-start:.25em;color:#555}",
        "</style></head><body><main>"
    ));
    for (index, text) in source.split('\n').enumerate() {
        let line = index + 1;
        let id = table.push(Record {
            id: 0,
            tag: "span",
            kind: "line",
            text,
            parent: None,
            ordinal: 0,
            heading: None,
            line: Some(line),
            digest: None,
        })?;
        write!(
            html,
            "<span data-demi-node=\"{id}\" data-demi-line=\"{line}\">"
        )
        .unwrap();
        escape_into(&mut html, text);
        html.push_str("</span>");
    }
    html.push_str("</main></body></html>");
    projection(html, table.finish())
}

pub(super) fn build(
    tree: &[Node],
    page: &str,
    files: &[Asset],
) -> Option<(HashMap<usize, usize>, String)> {
    let body = body(tree)?;
    let mut builder = Index {
        tree,
        page,
        files: files
            .iter()
            .map(|asset| (asset.path.as_str(), asset))
            .collect(),
        digests: HashMap::new(),
        markers: HashMap::new(),
        table: Table::new(),
    };
    builder.visit(body, None, &mut None, false, 0)?;
    // Evidence is optional: a full index must not lose comment mode because
    // the additional fingerprints would take it over the existing budget.
    let index = builder.table.finish();
    let index = with_shapes(tree, body, &builder.markers, &index).unwrap_or(index);
    Some((builder.markers, index))
}

// Fingerprint the prepared subtree, not just its flattened quote (a section, for
// example, quotes only its heading). Include the path of enclosing elements
// and heading/figure context, but never sibling content, IDs we assigned,
// or ordinals. The shell still checks the exact quote and uniqueness itself.
fn with_shapes(
    tree: &[Node],
    body: usize,
    markers: &HashMap<usize, usize>,
    index: &str,
) -> Option<String> {
    fn visit(
        tree: &[Node],
        node: usize,
        markers: &HashMap<usize, usize>,
        records: &mut [Value],
        parent: &[u8; 32],
        depth: usize,
    ) -> Option<[u8; 32]> {
        if depth > 128 {
            return None;
        }
        let n = &tree[node];
        if let Some(text) = &n.text {
            return Some(
                Sha256::new()
                    .chain_update(b"text")
                    .chain_update(text.as_bytes())
                    .finalize()
                    .into(),
            );
        }
        let attrs: Vec<(&str, &str)> = n
            .attrs
            .iter()
            .map(|a| (a.name.local.as_ref(), a.value.as_ref()))
            .collect();
        let record = markers.get(&node).map(|id| &records[id - 1]);
        let context = record.map(|r| (&r["heading"], &r["digest"]));
        let mut path = Sha256::new();
        path.update(parent);
        path.update(serde_json::to_vec(&(tag(tree, node), attrs, context)).ok()?);
        let path = path.finalize().into();
        let mut content = Sha256::new().chain_update(b"element");
        content.update(path);
        for child in children(tree, node) {
            content.update(visit(tree, child, markers, records, &path, depth + 1)?);
        }
        let shape: [u8; 32] = content.finalize().into();
        if let Some(id) = markers.get(&node) {
            records[id - 1]["shape"] = URL_SAFE_NO_PAD.encode(shape).into();
        }
        Some(shape)
    }

    let mut records: Vec<Value> = serde_json::from_str(index).ok()?;
    visit(tree, body, markers, &mut records, &[0; 32], 0)?;
    let extended = serde_json::to_string(&records).ok()?;
    (extended.len() <= MAX_INDEX_BYTES).then_some(extended)
}

struct Index<'a> {
    tree: &'a [Node],
    page: &'a str,
    files: HashMap<&'a str, &'a Asset>,
    digests: HashMap<String, [u8; 32]>,
    markers: HashMap<usize, usize>,
    table: Table,
}

impl Index<'_> {
    fn visit(
        &mut self,
        node: usize,
        mut parent: Option<usize>,
        heading: &mut Option<String>,
        in_figure: bool,
        depth: usize,
    ) -> Option<()> {
        if depth > 128 {
            return None;
        }
        let Some(tag) = tag(self.tree, node) else {
            return Some(());
        };
        let section = matches!(tag, "section" | "article");
        let mut scoped_heading = section.then(|| heading.clone()).flatten();
        let heading = if section {
            &mut scoped_heading
        } else {
            heading
        };
        let target = match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some(("heading", self.text(node)?, None)),
            "p" | "li" | "blockquote" | "pre" | "td" | "th" => Some((
                match tag {
                    "p" => "paragraph",
                    "li" => "list-item",
                    "blockquote" => "quote",
                    "pre" => "code",
                    _ => "cell",
                },
                self.text(node)?,
                None,
            )),
            "section" | "article" => {
                if let Some(node) = first_heading(self.tree, node, 0) {
                    let text = self.text(node)?.trim().to_owned();
                    if !text.is_empty() {
                        *heading = Some(text.clone());
                    }
                    Some(("section", text, None))
                } else {
                    None
                }
            }
            "figure" | "img" if tag == "figure" || !in_figure => self.figure(node, tag == "img")?,
            "style" | "title" => return Some(()),
            _ => None,
        };
        if let Some((kind, text, digest)) = target
            && (kind == "figure" || !text.trim().is_empty())
        {
            let id = self.table.push(Record {
                id: 0,
                tag,
                kind,
                text: &text,
                parent,
                ordinal: 0,
                heading: heading.as_deref(),
                line: None,
                digest: digest.as_deref(),
            })?;
            self.markers.insert(node, id);
            parent = Some(id);
            if kind == "heading" {
                *heading = Some(text.trim().to_owned());
            }
        }
        for child in children(self.tree, node) {
            self.visit(
                child,
                parent,
                heading,
                in_figure || tag == "figure",
                depth + 1,
            )?;
        }
        Some(())
    }

    fn text(&self, node: usize) -> Option<String> {
        let mut text = String::new();
        collect_text(self.tree, node, 0, &mut text)?;
        Some(text)
    }

    fn figure(&mut self, node: usize, standalone: bool) -> Option<Option<Figure>> {
        let mut caption = None;
        let mut alt = None;
        let mut combined = Sha256::new();
        let mut first = None;
        let mut count = 0;
        // The per-raster hashes are cached so repeated local references do
        // not repeatedly scan large asset bytes. Hash only admitted rasters.
        for index in subtree(self.tree, node) {
            match tag(self.tree, index) {
                Some("figcaption") if caption.is_none() => {
                    let text = self.text(index)?;
                    if !text.trim().is_empty() {
                        caption = Some(text);
                    }
                }
                Some("img") => {
                    let attrs = &self.tree[index].attrs;
                    if alt.is_none() {
                        alt = attr(attrs, "alt").filter(|value| !value.trim().is_empty());
                    }
                    let Some((_, parts)) =
                        attr(attrs, "src").and_then(|src| member_parts(src, self.page))
                    else {
                        continue;
                    };
                    let path = parts.join("/");
                    let Some(asset) = self
                        .files
                        .get(path.as_str())
                        .filter(|asset| asset.mime.starts_with("image/"))
                    else {
                        continue;
                    };
                    let digest = self
                        .digests
                        .entry(path)
                        .or_insert_with(|| Sha256::digest(&asset.bytes).into());
                    first.get_or_insert(*digest);
                    combined.update(*digest);
                    count += 1;
                }
                _ => {}
            }
        }
        if count == 0 && (standalone || (caption.is_none() && self.text(node)?.trim().is_empty())) {
            return Some(None);
        }
        let text = caption.unwrap_or_else(|| alt.unwrap_or_default().to_owned());
        let digest = first.map(|first| {
            if count == 1 {
                format!("{:x}", sha2::digest::Output::<Sha256>::from(first))
            } else {
                format!("{:x}", combined.finalize())
            }
        });
        Some(Some(("figure", text, digest)))
    }
}

type Figure = (&'static str, String, Option<String>);

fn collect_text(tree: &[Node], node: usize, depth: usize, text: &mut String) -> Option<()> {
    if depth > 128 {
        return None;
    }
    if let Some(value) = &tree[node].text {
        if text.len() + value.len() > MAX_RECORD_TEXT_BYTES {
            return None;
        }
        text.push_str(value);
    } else if !matches!(tag(tree, node), Some("style" | "title")) {
        for child in children(tree, node) {
            collect_text(tree, child, depth + 1, text)?;
        }
    }
    Some(())
}

fn tag(tree: &[Node], node: usize) -> Option<&str> {
    tree[node]
        .element
        .as_ref()
        .filter(|element| element.name.ns == ns!(html))
        .map(|element| element.name.local.as_ref())
}

fn children(tree: &[Node], node: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(tree[node].first, |index| tree[*index].next)
}

fn body(tree: &[Node]) -> Option<usize> {
    let html = children(tree, 0).find(|&node| tag(tree, node) == Some("html"))?;
    children(tree, html).find(|&node| tag(tree, node) == Some("body"))
}

fn heading_level(tag: Option<&str>) -> Option<u8> {
    match tag? {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

fn first_heading(tree: &[Node], node: usize, depth: usize) -> Option<usize> {
    if depth > 128 {
        return None;
    }
    children(tree, node).find_map(|child| {
        let name = tag(tree, child);
        if heading_level(name).is_some() {
            Some(child)
        } else if matches!(name, Some("section" | "article")) {
            None
        } else {
            first_heading(tree, child, depth + 1)
        }
    })
}

fn subtree(tree: &[Node], root: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(Some(root), move |&node| {
        if let Some(first) = tree[node].first {
            return Some(first);
        }
        let mut current = node;
        while current != root {
            if let Some(next) = tree[current].next {
                return Some(next);
            }
            current = tree[current].parent?;
        }
        None
    })
}

/// Markdown's prepared top-level headings start natural sections. Wrap them
/// only in the review tree; close at the next peer/higher heading. Headings
/// inside lists/quotes do not change the top-level document structure.
pub(super) fn markdown_sections(nodes: Vec<Node>) -> Vec<Node> {
    let Some(main) = body(&nodes)
        .and_then(|body| children(&nodes, body).find(|&node| tag(&nodes, node) == Some("main")))
    else {
        return nodes;
    };
    let original: Vec<_> = children(&nodes, main)
        .map(|child| (child, heading_level(tag(&nodes, child))))
        .collect();
    let tree = Tree(RefCell::new(nodes));
    let main = Handle(main, None);
    let mut scopes: Vec<(u8, Handle)> = Vec::new();
    for (node, heading) in original {
        if let Some(level) = heading {
            while scopes.last().is_some_and(|(lower, _)| *lower >= level) {
                scopes.pop();
            }
            let section = tree.create_element(
                QualName::new(None, ns!(html), local_name!("section")),
                Vec::new(),
                Default::default(),
            );
            let parent = scopes.last().map_or(&main, |(_, handle)| handle);
            tree.append(parent, NodeOrText::AppendNode(section.clone()));
            scopes.push((level, section));
        }
        if let Some((_, section)) = scopes.last() {
            tree.append(section, NodeOrText::AppendNode(Handle(node, None)));
        }
    }
    tree.finish()
}
