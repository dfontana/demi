//! Reversible General projection. Attribution comes from normalized metadata
//! joined to the live director/lead IDs, never from envelope headings.
use crate::graphics::{self, Gfx};
use crate::model::{ItemBody, ItemId, Tool, ToolOut};
use crate::selection::{CopyRow, Row};
use crate::theme;
use crate::wrap::{wrap_rows, wrap_rows_indent};
use demi_protocol::ids::AgentId;
use demi_protocol::meta::{ProjectReplyContext, ProjectResultProvenance};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::collections::HashMap;

// Rosé Pine Dawn Foam and Love have useful contrast on light and dark panes.
const FOAM: Style = Style::new().fg(Color::Rgb(86, 148, 159));
const LOVE: Style = Style::new().fg(Color::Rgb(180, 99, 122));

#[derive(PartialEq)]
pub(crate) struct Scope {
    pub root: AgentId,
    pub director: String,
    pub leads: HashMap<AgentId, String>,
    pub raw: bool,
}

impl Scope {
    pub fn label(&self, project: &ProjectResultProvenance) -> Option<&str> {
        if self.root == project.root_id {
            self.leads.get(&project.lead_id).map(String::as_str)
        } else {
            None
        }
    }
}

pub(crate) enum Activity {
    Source(ProjectReplyContext),
    Reply(ProjectReplyContext),
    OwnerText,
}

/// The projection is in the per-item cache key. A rename, mode/scope change,
/// or a source loaded/revised elsewhere in the transcript can change this key
/// without changing the assistant row itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Projection {
    Native,
    OwnerText,
    Source {
        label: String,
        rail: Style,
        raw: bool,
    },
    Reply {
        label: String,
        rail: Style,
    },
}

pub(crate) struct Groups<'a> {
    rails: HashMap<ItemId, Style>,
    // None means that this ID is ambiguous in the loaded transcript. Keep
    // also out-of-scope sources to distinguish a mismatch from absent history.
    sources: HashMap<&'a str, Option<(ItemId, &'a ProjectResultProvenance)>>,
}

impl<'a> Groups<'a> {
    pub fn new(
        scope: Option<&Scope>,
        activities: impl Iterator<Item = (ItemId, &'a Activity)>,
    ) -> Self {
        let mut groups = Self {
            rails: HashMap::new(),
            sources: HashMap::new(),
        };
        let Some(scope) = scope else {
            return groups;
        };
        let mut next = FOAM;
        for (id, activity) in activities {
            if let Activity::Source(ctx) = activity {
                groups
                    .sources
                    .entry(&ctx.source_id)
                    .and_modify(|existing| *existing = None)
                    .or_insert(Some((id, &ctx.project)));
                if scope.label(&ctx.project).is_some() {
                    groups.rails.insert(id, next);
                    next = if next == FOAM { LOVE } else { FOAM };
                }
            }
        }
        groups
    }

    pub fn project(
        &self,
        scope: Option<&Scope>,
        id: ItemId,
        activity: Option<&Activity>,
    ) -> Projection {
        let (Some(scope), Some(activity)) = (scope, activity) else {
            return Projection::Native;
        };
        match activity {
            Activity::OwnerText => Projection::OwnerText,
            Activity::Source(ctx) => {
                let Some(label) = scope.label(&ctx.project) else {
                    return Projection::Native;
                };
                Projection::Source {
                    label: display_name(label, "Project lead"),
                    rail: self.rails[&id],
                    raw: scope.raw,
                }
            }
            Activity::Reply(ctx) => {
                let Some(lead) = scope.label(&ctx.project) else {
                    return Projection::Native;
                };
                let rail = match self.sources.get(ctx.source_id.as_str()) {
                    Some(Some((source, project))) if *source < id && *project == &ctx.project => {
                        self.rails[source]
                    }
                    // Missing history need not hide independently attested
                    // reply attribution. Without a source, it gets no group color.
                    None => theme::MUTED,
                    _ => return Projection::Native,
                };
                let director = display_name(&scope.director, "Demi");
                let lead = display_name(lead, "Project lead");
                Projection::Reply {
                    label: format!("{director} · re {lead}"),
                    rail,
                }
            }
        }
    }
}

fn display_name(name: &str, fallback: &str) -> String {
    fn unsafe_inline(c: char) -> bool {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }
    let name = name.trim();
    if !name
        .chars()
        .any(|c| !c.is_whitespace() && !unsafe_inline(c))
    {
        return fallback.to_owned();
    }
    name.chars()
        .map(|c| if unsafe_inline(c) { '�' } else { c })
        .collect()
}

/// A conservative exception to hiding generic tool output: old waits and
/// mixed-lane results have no typed author, but their correspondence must
/// remain inspectable. Recognizing a tool or its output here does not attest
/// the author or assign a project.
pub(crate) fn plausible_mail(tool: &Tool) -> bool {
    matches!(tool.name.as_str(), "wait" | "result")
        && tool.output.iter().any(|out| match out {
            ToolOut::Text(text) | ToolOut::Terminal(text) | ToolOut::Markdown(text) => !matches!(
                text.trim(),
                "" | "Nothing settled yet." | "No settled result yet."
            ),
            _ => false,
        })
}

fn result_envelopes(text: &str) -> Option<Vec<crate::markup::Envelope<'_>>> {
    crate::markup::envelopes(text)
        .filter(|all| all.iter().all(|e| e.kind == crate::markup::Kind::Result))
}

/// Strip only the presentation wrapper from a proven result batch. Use
/// ordinary Markdown for each body: nested tags are literal data, not senders.
fn source_rows(text: &str, width: usize, mut gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    let Some(envelopes) = result_envelopes(text) else {
        let rows = crate::markdown::document(text, width, gfx);
        // Preserve visible data even when Markdown has only hidden definitions.
        return if rows.is_empty() {
            literal_rows(text, width)
        } else {
            rows
        };
    };
    let mut rows = Vec::new();
    for envelope in envelopes {
        if !rows.is_empty() {
            rows.push(Row::from(Line::default()));
        }
        // The producer guards literal end tags inside bodies. This layout
        // can restore them because `document` never interprets them as mail.
        let text = envelope.body.replace("<\\/agent-result", "</agent-result");
        let body = crate::markdown::document(&text, width, gfx.as_deref_mut());
        rows.extend(if body.is_empty() {
            literal_rows(&text, width)
        } else {
            body
        });
    }
    rows
}

fn literal_rows(text: &str, width: usize) -> Vec<Row> {
    wrap_rows_indent(Line::from(Span::raw(text.to_owned())), width, Some(0))
}

fn source_gist(text: &str) -> Line<'static> {
    match result_envelopes(text) {
        Some(envelopes) => crate::markdown::envelope_gist(&envelopes, false),
        None => crate::markdown::document_gist(text),
    }
}

fn text_outputs(tool: &Tool) -> impl Iterator<Item = &str> {
    tool.output.iter().filter_map(|out| match out {
        ToolOut::Text(text) | ToolOut::Markdown(text) | ToolOut::Terminal(text) => {
            Some(text.as_str())
        }
        _ => None,
    })
}

pub(crate) fn rows(
    projection: &Projection,
    body: &ItemBody,
    width: usize,
    expanded: bool,
    mut gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    let (label, style) = match projection {
        Projection::Source { label, rail, .. } | Projection::Reply { label, rail } => {
            (label, *rail)
        }
        Projection::OwnerText => {
            return match body {
                ItemBody::User(text) | ItemBody::Mail(text) => wrap_rows_indent(
                    Line::from(Span::raw(text.clone())).style(theme::OWNER),
                    width,
                    Some(0),
                ),
                _ => Vec::new(),
            };
        }
        Projection::Native => unreachable!("native rows use the normal layout"),
    };
    // Drop the padding before the rail so wide graphemes still fit at width
    // three. At width one the content wins.
    let indent = match width {
        0 | 1 => 0,
        2 | 3 => 1,
        _ => 2,
    };
    let inner = width - indent;
    let heading = theme::STRONG.patch(style);
    let mut rows = wrap_rows(Line::from(Span::styled(label.clone(), heading)), inner);
    for label_row in &mut rows {
        // The label and gutter are UI, not part of either underlying message.
        label_row.copy = CopyRow::default();
    }
    match (projection, body) {
        (Projection::Source { raw: false, .. }, ItemBody::User(text) | ItemBody::Mail(text)) => {
            rows.extend(source_rows(text, inner, gfx));
        }
        (Projection::Source { raw: true, .. }, ItemBody::User(text) | ItemBody::Mail(text)) => {
            if expanded {
                rows.extend(literal_rows(text, inner));
            } else {
                rows.push(Row::from(crate::wrap::truncate(source_gist(text), inner)));
            }
        }
        (Projection::Source { raw: false, .. }, ItemBody::Tool(tool)) => {
            for text in text_outputs(tool) {
                rows.extend(source_rows(text, inner, gfx.as_deref_mut()));
            }
        }
        (Projection::Source { raw: true, .. }, ItemBody::Tool(tool)) => {
            let summary = text_outputs(tool)
                .next()
                .map(|text| source_gist(text).to_string())
                .unwrap_or_default();
            rows.push(Row::from(crate::tool::header_with_summary(
                tool, inner, summary,
            )));
            if expanded {
                for text in text_outputs(tool) {
                    rows.extend(literal_rows(text, inner));
                }
            }
        }
        (Projection::Reply { .. }, ItemBody::Assistant(md)) => {
            rows.extend(crate::markdown::document(md, inner, gfx));
        }
        (Projection::Reply { .. }, ItemBody::Image(image)) => {
            rows.extend(graphics::lines(image, inner, gfx));
        }
        _ => {}
    }
    if indent > 0 {
        for row in &mut rows {
            // Don't patch the line or the other spans: Kitty placeholder cells
            // carry the image ID in their indexed foreground color.
            row.indent(indent);
            row.line.spans[0] =
                Span::styled(if indent == 2 { "│ " } else { "│" }, style.not_reversed());
        }
    }
    rows
}
