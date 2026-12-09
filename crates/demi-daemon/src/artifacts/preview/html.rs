//! Parse with HTML5 tree construction (including namespaces, table insertion
//! and raw text), then serialize only explicitly admitted markup. No original
//! tags, attribute syntax, doctype, comments or foreign markup are emitted.
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashMap, HashSet},
    fmt::Write,
    rc::Rc,
};

use anyhow::{Result, ensure};
use html5ever::interface::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, ParseOpts, QualName, ns, parse_document};

mod review;

use super::{
    Asset, CSS, Kind, Notes, Reference, ReviewProjection, css, escape_into, escaped, member_parts,
    member_url,
};
pub(super) use review::review_text;

pub(super) fn passive(
    source: &str,
    path: &str,
    members: &HashMap<String, Kind>,
    notes: &mut Notes,
) -> Result<String> {
    serialize(&parse(source), path, members, notes, None)
}

/// Parse the already prepared entry, so omitted markup and rejected references
/// cannot participate in the target table. Use the same allowlisted writer for
/// the rendition; only the generated markers and removal of navigation differ.
pub(super) fn review(
    source: &str,
    path: &str,
    members: &HashMap<String, Kind>,
    files: &[Asset],
) -> Option<ReviewProjection> {
    let mut tree = parse(source);
    if members[path] == Kind::Markdown {
        tree = review::markdown_sections(tree);
    }
    let (markers, index) = review::build(&tree, path, files)?;
    let marks = ReviewMarks {
        by_node: &markers,
        outline_only: pointer_override(&tree, path, files),
    };
    let html = serialize(&tree, path, members, &mut Notes::default(), Some(marks)).ok()?;
    review::projection(html, index)
}

fn pointer_override(tree: &[Node], page: &str, files: &[Asset]) -> bool {
    let sheets: HashMap<_, _> = files
        .iter()
        .filter(|asset| asset.mime == CSS)
        .map(|asset| {
            (
                asset.path.as_str(),
                std::str::from_utf8(&asset.bytes).expect("prepared CSS is UTF-8"),
            )
        })
        .collect();
    let mut checked = HashSet::new();
    tree.iter().enumerate().any(|(index, node)| {
        let Some(element) = node
            .element
            .as_ref()
            .filter(|element| element.name.ns == ns!(html))
        else {
            return false;
        };
        if attr(&node.attrs, "style").is_some_and(css::pointer_override) {
            return true;
        }
        match element.name.local.as_ref() {
            "style" => css::pointer_override(&raw_text(tree, index)),
            "link" => attr(&node.attrs, "href")
                .and_then(|src| member_parts(src, page))
                .map(|(_, parts)| parts.join("/"))
                .filter(|path| checked.insert(path.clone()))
                .and_then(|path| sheets.get(path.as_str()))
                .is_some_and(|css| css::pointer_override(css)),
            _ => false,
        }
    })
}

fn parse(source: &str) -> Vec<Node> {
    let mut opts = ParseOpts::default();
    opts.tree_builder.drop_doctype = true;
    parse_document(Tree::default(), opts).one(source)
}

fn serialize(
    tree: &[Node],
    path: &str,
    members: &HashMap<String, Kind>,
    notes: &mut Notes,
    review: Option<ReviewMarks<'_>>,
) -> Result<String> {
    let mut preview = Preview {
        tree,
        path,
        members,
        notes,
        review,
        out: String::from("<!doctype html>\n"),
    };
    preview.children(0, 0)?;
    Ok(preview.out)
}

struct ReviewMarks<'a> {
    by_node: &'a HashMap<usize, usize>,
    outline_only: bool,
}

struct Preview<'a> {
    tree: &'a [Node],
    path: &'a str,
    members: &'a HashMap<String, Kind>,
    notes: &'a mut Notes,
    review: Option<ReviewMarks<'a>>,
    out: String,
}

impl Preview<'_> {
    fn children(&mut self, parent: usize, depth: usize) -> Result<()> {
        ensure!(
            depth <= 128,
            "artifact HTML too deeply nested: {}",
            self.path
        );
        let mut next = self.tree[parent].first;
        while let Some(child) = next {
            self.node(child, depth)?;
            next = self.tree[child].next;
        }
        Ok(())
    }

    fn node(&mut self, index: usize, depth: usize) -> Result<()> {
        let node = &self.tree[index];
        if let Some(text) = &node.text {
            escape_into(&mut self.out, text);
            return Ok(());
        }
        let Some(element) = &node.element else {
            return Ok(());
        };
        if element.name.ns != ns!(html) {
            self.notes.html = true;
            return Ok(());
        }
        let tag = element.name.local.as_ref();
        match tag {
            "script" => self.notes.script = true,
            "base" | "iframe" | "frame" | "frameset" | "embed" | "object" | "template"
            | "noscript" | "form" | "input" | "select" | "textarea" | "button" | "audio"
            | "video" | "source" | "track" | "canvas" | "xmp" | "plaintext" => {
                self.notes.html = true
            }
            "meta" => {
                // The output supplies its own UTF-8 and viewport declarations.
                if attr(&node.attrs, "charset").is_none()
                    && !attr(&node.attrs, "name")
                        .is_some_and(|n| n.eq_ignore_ascii_case("viewport"))
                {
                    self.notes.html = true;
                }
            }
            "style" => self.style(index),
            "link" => {
                if !attr(&node.attrs, "rel")
                    .is_some_and(|rel| rel.eq_ignore_ascii_case("stylesheet"))
                {
                    self.notes.html = true;
                } else if let Some(url) =
                    attr(&node.attrs, "href").and_then(|url| self.reference(url, Reference::Style))
                {
                    // Review must witness a successful stylesheet load. The
                    // frame controller activates the prepared relative URL
                    // only after installing load/error listeners on this link.
                    let attr = if self.review.is_some() {
                        "data-demi-style"
                    } else {
                        "href"
                    };
                    write!(
                        self.out,
                        "<link rel=\"stylesheet\" {attr}=\"{}\">",
                        escaped(&url)
                    )
                    .unwrap();
                    if node
                        .attrs
                        .iter()
                        .any(|attribute| !matches!(attribute.name.local.as_ref(), "rel" | "href"))
                    {
                        self.notes.html = true;
                    }
                }
            }
            "title" => {
                self.out.push_str("<title>");
                let title = raw_text(self.tree, index);
                escape_into(&mut self.out, &title);
                self.out.push_str("</title>");
            }
            "html" | "head" | "body" | "main" | "article" | "section" | "aside" | "nav"
            | "header" | "footer" | "address" | "div" | "span" | "h1" | "h2" | "h3" | "h4"
            | "h5" | "h6" | "p" | "ul" | "ol" | "li" | "dl" | "dt" | "dd" | "pre" | "code"
            | "samp" | "kbd" | "var" | "strong" | "em" | "b" | "i" | "u" | "s" | "small"
            | "mark" | "q" | "blockquote" | "cite" | "abbr" | "sub" | "sup" | "ins" | "del"
            | "time" | "figure" | "figcaption" | "table" | "caption" | "thead" | "tbody"
            | "tfoot" | "tr" | "th" | "td" | "colgroup" | "col" | "a" | "img" | "br" | "hr"
            | "wbr" | "details" | "summary" => {
                write!(self.out, "<{tag}").unwrap();
                if let Some(review) = &self.review {
                    if let Some(id) = review.by_node.get(&index) {
                        write!(self.out, " data-demi-node=\"{id}\"").unwrap();
                    }
                    if tag == "html" && review.outline_only {
                        self.out.push_str(" data-demi-outline-only");
                    }
                }
                for attribute in &node.attrs {
                    self.attribute(tag, attribute);
                }
                self.out.push('>');
                if tag == "head" {
                    self.out.push_str("<meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
                }
                if !matches!(tag, "img" | "br" | "hr" | "wbr" | "col") {
                    // HTML parsing ignores the first LF immediately after a
                    // <pre> start tag. Preserve the prepared tree's text when
                    // serializing the separately parsed review rendition.
                    if self.review.is_some()
                        && tag == "pre"
                        && node
                            .first
                            .and_then(|first| self.tree[first].text.as_ref())
                            .is_some_and(|text| text.starts_with('\n'))
                    {
                        self.out.push('\n');
                    }
                    self.children(index, depth + 1)?;
                    write!(self.out, "</{tag}>").unwrap();
                }
            }
            _ => {
                self.notes.html = true;
                // Preserve text/semantic content inside unsupported wrappers.
                self.children(index, depth + 1)?;
            }
        }
        Ok(())
    }

    fn reference(&mut self, raw: &str, usage: Reference) -> Option<String> {
        let url = member_url(raw, self.path, self.members, usage);
        self.notes.reference |= url.is_none();
        url
    }

    fn attribute(&mut self, tag: &str, attr: &Attribute) {
        if attr.name.ns != ns!() {
            self.notes.html = true;
            return;
        }
        let name = attr.name.local.as_ref();
        let value = attr.value.as_ref();
        let value = match (tag, name) {
            (_, "style") => {
                if !css::passive(value) {
                    self.notes.css = true;
                    return;
                }
                Cow::Borrowed(value)
            }
            ("a", "href") if self.review.is_some() => return,
            ("a", "href") => {
                let Some(url) = self.reference(value, Reference::Page) else {
                    return;
                };
                Cow::Owned(url)
            }
            ("img", "src") => {
                let Some(url) = self.reference(value, Reference::Image) else {
                    return;
                };
                Cow::Owned(url)
            }
            (
                _,
                "id" | "class" | "title" | "lang" | "dir" | "role" | "aria-label" | "aria-hidden",
            )
            | ("img", "alt" | "width" | "height")
            | ("td" | "th", "colspan" | "rowspan" | "align")
            | ("th", "scope")
            | ("ol", "start")
            | ("time", "datetime")
            | ("details", "open") => Cow::Borrowed(value),
            _ => {
                self.notes.html = true;
                return;
            }
        };
        write!(self.out, " {name}=\"").unwrap();
        escape_into(&mut self.out, &value);
        self.out.push('"');
    }

    fn style(&mut self, index: usize) {
        let css = raw_text(self.tree, index);
        if css::passive(&css) {
            self.out.push_str("<style>");
            self.out.push_str(&css);
            self.out.push_str("</style>");
        } else {
            self.notes.css = true;
        }
    }
}

fn raw_text(tree: &[Node], index: usize) -> String {
    let mut out = String::new();
    let mut child = tree[index].first;
    while let Some(index) = child {
        let node = &tree[index];
        if let Some(text) = &node.text {
            out.push_str(text);
        }
        child = node.next;
    }
    out
}

fn attr<'a>(attrs: &'a [Attribute], local: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name.ns == ns!() && &*a.name.local == local)
        .map(|a| a.value.as_ref())
}

// Flat arena avoids recursion during drop. Only element names and the minimum
// tree-builder metadata travel in handles. Sibling links allow foster parenting
// and the adoption agency to move nodes without scanning a child array.
struct Tree(RefCell<Vec<Node>>);

impl Default for Tree {
    fn default() -> Self {
        Self(RefCell::new(vec![Node::default()]))
    }
}

#[derive(Default)]
struct Node {
    element: Option<Rc<Element>>,
    attrs: Vec<Attribute>,
    text: Option<StrTendril>,
    parent: Option<usize>,
    prev: Option<usize>,
    next: Option<usize>,
    first: Option<usize>,
    last: Option<usize>,
}

struct Element {
    name: QualName,
    template: Option<usize>,
    mathml_integration: bool,
}

#[derive(Clone)]
struct Handle(usize, Option<Rc<Element>>);

impl Tree {
    fn add(&self, node: Node) -> Handle {
        let mut arena = self.0.borrow_mut();
        let h = Handle(arena.len(), node.element.clone());
        arena.push(node);
        h
    }

    fn detach(nodes: &mut [Node], child: usize) {
        let parent = nodes[child].parent.take();
        let prev = nodes[child].prev.take();
        let next = nodes[child].next.take();
        if let Some(prev) = prev {
            nodes[prev].next = next;
        } else if let Some(parent) = parent {
            nodes[parent].first = next;
        }
        if let Some(next) = next {
            nodes[next].prev = prev;
        } else if let Some(parent) = parent {
            nodes[parent].last = prev;
        }
    }

    fn insert(&self, parent: Option<usize>, before: Option<usize>, item: NodeOrText<Handle>) {
        let mut nodes = self.0.borrow_mut();
        let child = match item {
            NodeOrText::AppendNode(h) => {
                Self::detach(&mut nodes, h.0);
                h.0
            }
            NodeOrText::AppendText(text) => {
                let prev = if let Some(before) = before {
                    nodes[before].prev
                } else {
                    parent.and_then(|i| nodes[i].last)
                };
                if let Some(previous_text) = prev.and_then(|i| nodes[i].text.as_mut()) {
                    previous_text.push_tendril(&text);
                    return;
                }
                let child = nodes.len();
                nodes.push(Node {
                    text: Some(text),
                    ..Node::default()
                });
                child
            }
        };
        let prev = if let Some(before) = before {
            nodes[before].prev
        } else {
            parent.and_then(|i| nodes[i].last)
        };
        nodes[child].parent = parent;
        nodes[child].prev = prev;
        nodes[child].next = before;
        if let Some(prev) = prev {
            nodes[prev].next = Some(child);
        } else if let Some(parent) = parent {
            nodes[parent].first = Some(child);
        }
        if let Some(before) = before {
            nodes[before].prev = Some(child);
        } else if let Some(parent) = parent {
            nodes[parent].last = Some(child);
        }
    }
}

impl TreeSink for Tree {
    type Handle = Handle;
    type Output = Vec<Node>;
    type ElemName<'a> = &'a QualName;

    fn finish(self) -> Vec<Node> {
        self.0.into_inner()
    }
    fn parse_error(&self, _: Cow<'static, str>) {}
    fn set_quirks_mode(&self, _: QuirksMode) {}
    fn get_document(&self) -> Handle {
        Handle(0, None)
    }
    fn same_node(&self, a: &Handle, b: &Handle) -> bool {
        a.0 == b.0
    }
    fn elem_name<'a>(&'a self, h: &'a Handle) -> &'a QualName {
        &h.1.as_ref().unwrap().name
    }
    fn get_template_contents(&self, h: &Handle) -> Handle {
        Handle(h.1.as_ref().unwrap().template.unwrap(), None)
    }
    fn is_mathml_annotation_xml_integration_point(&self, h: &Handle) -> bool {
        h.1.as_ref().is_some_and(|e| e.mathml_integration)
    }
    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        let element = Rc::new(Element {
            name,
            template: flags.template.then(|| self.add(Node::default()).0),
            mathml_integration: flags.mathml_annotation_xml_integration_point,
        });
        self.add(Node {
            element: Some(element),
            attrs,
            ..Node::default()
        })
    }
    fn create_comment(&self, _: StrTendril) -> Handle {
        self.add(Node::default())
    }
    fn create_pi(&self, _: StrTendril, _: StrTendril) -> Handle {
        self.add(Node::default())
    }
    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {}
    fn append(&self, parent: &Handle, item: NodeOrText<Handle>) {
        self.insert(Some(parent.0), None, item);
    }
    fn append_before_sibling(&self, sibling: &Handle, item: NodeOrText<Handle>) {
        let parent = self.0.borrow()[sibling.0].parent;
        self.insert(parent, Some(sibling.0), item);
    }
    fn append_based_on_parent_node(
        &self,
        el: &Handle,
        previous: &Handle,
        item: NodeOrText<Handle>,
    ) {
        if self.0.borrow()[el.0].parent.is_some() {
            self.append_before_sibling(el, item);
        } else {
            self.append(previous, item);
        }
    }
    fn add_attrs_if_missing(&self, h: &Handle, attrs: Vec<Attribute>) {
        let mut nodes = self.0.borrow_mut();
        let existing = &mut nodes[h.0].attrs;
        for attr in attrs {
            if !existing.iter().any(|old| old.name == attr.name) {
                existing.push(attr);
            }
        }
    }
    fn remove_from_parent(&self, h: &Handle) {
        Self::detach(&mut self.0.borrow_mut(), h.0);
    }
    fn reparent_children(&self, h: &Handle, parent: &Handle) {
        loop {
            let first = self.0.borrow()[h.0].first;
            let Some(child) = first else { break };
            // insert uses only the handle's index.
            self.append(parent, NodeOrText::AppendNode(Handle(child, None)));
        }
    }
}
