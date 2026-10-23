//! Demi-owned glue: normalized transcript items (DESIGN §7, trimmed) rendered through the
//! vendored Codex modules. Everything Codex-specific stays below this module.

#[cfg(feature = "merman")]
pub mod mermaid;

use crate::diff_model::FileChange;
use crate::markdown_render::ListSpacing;
use crate::render::highlight::highlight_code_to_lines;
use crate::terminal_hyperlinks::visible_lines;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ---- §7 vocabulary (subset) ------------------------------------------------------------------
pub enum Block { Text(String), Thinking { text: String, redacted: bool } }
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolKind { Read, Search, Edit, Execute, Fetch, Delegate, Todo, Mcp, Question, Other }
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus { Pending, Running, Done, Failed, Cancelled }
pub enum ToolOut {
    Text(String),
    Markdown(String),
    Diff { path: PathBuf, old: Option<String>, new: String },
    Terminal { text: String, exit_code: Option<i32> },
}
pub enum TranscriptItem {
    User { text: String },
    Assistant { blocks: Vec<Block> },
    Tool { name: String, kind: ToolKind, title: String, params: String, status: ToolStatus, output: Vec<ToolOut> },
}

pub struct RenderOpts<'a> { pub width: u16, pub cwd: &'a Path, pub expanded: bool, pub show_thinking: bool }

// ---- markdown --------------------------------------------------------------------------------
pub fn markdown(src: &str, width: usize, cwd: &Path) -> Vec<Line<'static>> {
    visible_lines(crate::markdown::render_markdown_agent_with_list_spacing(
        src, Some(width), Some(cwd), None, ListSpacing::AfterMultiline,
    ))
}

/// Streaming assistant text: blocks before the last top-level block are rendered once and cached;
/// only the tail block is re-rendered per delta (Codex's `last_top_level_block_start`).
pub struct StreamingMarkdown { src: String, stable_len: usize, stable: Vec<Line<'static>>, width: usize, cwd: PathBuf }
impl StreamingMarkdown {
    pub fn new(width: usize, cwd: &Path) -> Self {
        Self { src: String::new(), stable_len: 0, stable: Vec::new(), width, cwd: cwd.into() }
    }
    pub fn push(&mut self, delta: &str) -> Vec<Line<'static>> {
        self.src.push_str(delta);
        let tail = &self.src[self.stable_len..];
        let r = crate::markdown::render_streaming_markdown_agent_with_links_and_cwd(
            tail, Some(self.width), Some(&self.cwd), ListSpacing::Compact,
        );
        let freeze = r.last_top_level_block_start.filter(|_| !r.has_reference_link_definition);
        // Holdback (cf. Codex streaming/table_holdback.rs): only freeze at a blank-line boundary,
        // so a table/list can't be split by a block boundary pulldown reports mid-row.
        let tail = &self.src[self.stable_len..];
        if let Some(b) = freeze.filter(|b| *b > 0 && tail[..*b].ends_with("\n\n")) {
            // Freeze the completed prefix: render it alone so the cache is self-consistent.
            let prefix = self.src[self.stable_len..self.stable_len + b].to_string();
            if !self.stable.is_empty() { self.stable.push(Line::default()); }
            let mut lines = markdown(&prefix, self.width, &self.cwd);
            while lines.last().is_some_and(|l| l.width() == 0) { lines.pop(); }
            self.stable.extend(lines);
            self.stable_len += b;
        }
        self.frame()
    }
    pub fn frame(&self) -> Vec<Line<'static>> {
        let mut out = self.stable.clone();
        let tail = markdown(&self.src[self.stable_len..], self.width, &self.cwd);
        if !out.is_empty() && !tail.is_empty() { out.push(Line::default()); }
        out.extend(tail);
        out
    }
    pub fn finish(&self) -> Vec<Line<'static>> { markdown(&self.src, self.width, &self.cwd) }
}

// ---- items -----------------------------------------------------------------------------------
pub fn render_item(item: &TranscriptItem, o: &RenderOpts) -> Vec<Line<'static>> {
    let w = o.width as usize;
    let mut out = vec![Line::default()];
    match item {
        TranscriptItem::User { text } => {
            let bg = Style::default().bg(Color::Rgb(52, 53, 65));
            for l in textwrap::wrap(text, w.saturating_sub(2).max(1)) {
                let pad = w.saturating_sub(2 + crate::width::display_width(&l));
                out.push(Line::from(vec![Span::raw(" "), Span::raw(l.into_owned()), Span::raw(" ".repeat(pad + 1))]).style(bg));
            }
        }
        TranscriptItem::Assistant { blocks } => {
            for (i, b) in blocks.iter().enumerate() {
                if i > 0 { out.push(Line::default()); }
                match b {
                    Block::Text(md) => out.extend(markdown(md, w, o.cwd)),
                    Block::Thinking { .. } if !o.show_thinking => out.push(Line::from("Thinking…".dim().italic())),
                    Block::Thinking { text, redacted } => {
                        let t = if *redacted { "(redacted)" } else { text };
                        out.extend(textwrap::wrap(t, w.max(1)).into_iter().map(|l| Line::from(l.into_owned().dim().italic())));
                    }
                }
            }
        }
        TranscriptItem::Tool { .. } => out.extend(tool(item, o)),
    }
    out
}

fn tool(item: &TranscriptItem, o: &RenderOpts) -> Vec<Line<'static>> {
    let TranscriptItem::Tool { name, kind, title, params, status, output } = item else { unreachable!() };
    let w = o.width as usize;
    let (glyph, gstyle) = match status {
        ToolStatus::Pending => ("○", Style::default().dim()),
        ToolStatus::Running => ("◐", Style::default().cyan()),
        ToolStatus::Done => ("✓", Style::default().green()),
        ToolStatus::Failed => ("✗", Style::default().red()),
        ToolStatus::Cancelled => ("⊘", Style::default().dim()),
    };
    // Unknown/MCP tools: owner's compact `name <state> <params…> → <summary>`; known kinds put the
    // state glyph first and use the adapter's title ("edit src/a.ts") as name+params.
    let mut head = if matches!(kind, ToolKind::Other | ToolKind::Mcp) {
        vec![Span::from(name.clone()).bold(), " ".into(), Span::styled(glyph, gstyle), " ".into(), Span::from(params.clone())]
    } else {
        vec![Span::styled(glyph, gstyle), " ".into(), Span::from(title.clone()).bold()]
    };
    if let Some(s) = summary(output) { head.push(" → ".dim()); head.push(Span::from(s).dim()); }
    let mut out = crate::wrapping::word_wrap_line(&Line::from(head), crate::wrapping::RtOptions::new(w).subsequent_indent(Line::from("    ")))
        .into_iter().map(|l| crate::render::line_utils::line_to_static(&l)).collect::<Vec<_>>();
    let body_w = w.saturating_sub(2).max(10);
    for out_item in output {
        let body: Vec<Line<'static>> = match out_item {
            // Diffs are the point of an edit card: always shown (collapsed limits them to 12 rows).
            ToolOut::Diff { path, old, new } => {
                let change = match old {
                    Some(old) => FileChange::Update { unified_diff: diffy::create_patch(old, new).to_string(), move_path: None },
                    None => FileChange::Add { content: new.clone() },
                };
                let lines = crate::diff_render::create_diff_summary(&HashMap::from([(path.clone(), change)]), o.cwd, body_w);
                let lines = lines.into_iter().skip(1).collect::<Vec<_>>(); // drop Codex's "• Edited" header; our row is the header
                if o.expanded { lines } else { tail(lines, 12, false) }
            }
            _ if !o.expanded => continue,
            ToolOut::Terminal { text, exit_code } => {
                let mut l: Vec<Line<'static>> = text.lines().map(|s| Line::from(s.to_string().dim())).collect();
                if let Some(c) = exit_code.filter(|c| *c != 0) { l.push(Line::from(format!("exit {c}").red())); }
                wrap_all(l, body_w)
            }
            ToolOut::Text(t) if *kind == ToolKind::Read => wrap_all(highlight_code_to_lines(t, lang_for(title)), body_w),
            ToolOut::Text(t) => wrap_all(t.lines().map(|s| Line::from(s.to_string().dim())).collect(), body_w),
            ToolOut::Markdown(m) => markdown(m, body_w, o.cwd),
        };
        out.extend(body.into_iter().map(|mut l| { l.spans.insert(0, Span::raw("  ")); l }));
    }
    out
}

fn summary(output: &[ToolOut]) -> Option<String> {
    output.iter().find_map(|o| match o {
        ToolOut::Diff { old, new, .. } => {
            let (a, r) = crate::diff_render::calculate_add_remove_from_diff(&diffy::create_patch(old.as_deref().unwrap_or(""), new).to_string());
            Some(format!("+{a} -{r}"))
        }
        ToolOut::Terminal { text, exit_code } => Some(match exit_code {
            Some(c) if *c != 0 => format!("exit {c}, {} lines", text.lines().count()),
            _ => text.lines().last().unwrap_or("").trim().to_string(),
        }),
        ToolOut::Text(t) => Some(t.lines().next().filter(|_| t.lines().count() == 1).map(str::to_string).unwrap_or_else(|| format!("{} lines", t.lines().count()))),
        ToolOut::Markdown(_) => None,
    })
}

fn tail(lines: Vec<Line<'static>>, n: usize, from_end: bool) -> Vec<Line<'static>> {
    if lines.len() <= n { return lines; }
    let hidden = lines.len() - n;
    let note = Line::from(format!("… {hidden} more lines (enter to expand)").dim());
    if from_end { std::iter::once(note).chain(lines.into_iter().skip(hidden)).collect() } else { lines.into_iter().take(n).chain(std::iter::once(note)).collect() }
}

fn wrap_all(lines: Vec<Line<'static>>, w: usize) -> Vec<Line<'static>> {
    crate::wrapping::word_wrap_lines(&lines, crate::wrapping::RtOptions::new(w))
}

fn lang_for(path: &str) -> &str {
    Path::new(path.split_whitespace().last().unwrap_or("")).extension().and_then(|e| e.to_str()).unwrap_or("txt")
}
