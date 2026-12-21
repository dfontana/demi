//! Reversible chat projection. Attribution comes from uniquely identified
//! normalized evidence, never from envelope text or the current agent list.
use crate::graphics::{self, Gfx};
use crate::model::{ItemBody, ItemId, Tool, ToolOut};
use crate::selection::{CopyRow, Row};
use crate::theme;
use crate::wrap::{wrap_rows, wrap_rows_indent};
use demi_protocol::chat::{ChatBlockKey, ChatBlockKind, ChatTopicLinkV2};
use demi_protocol::ids::AgentId;
use demi_protocol::meta::{
    CoordinationNotice, CoordinationNoticeKind, ProjectReplyContext, ProjectResultProvenance,
};
use demi_protocol::topics::TopicLinkV2;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

// Rosé Pine Dawn Foam and Love have useful contrast on light and dark panes.
const FOAM: Style = Style::new().fg(Color::Rgb(86, 148, 159));
const LOVE: Style = Style::new().fg(Color::Rgb(180, 99, 122));
/// A neutral gray on either light or dark themes, not a theme's ANSI gray slot.
pub(crate) const DIRECT_RAIL: Style = Style::new().fg(Color::Indexed(248));

#[derive(PartialEq)]
pub(crate) struct Scope {
    pub root: AgentId,
    pub director: String,
    pub leads: HashMap<AgentId, String>,
    pub raw: bool,
}

/// A presentation-only control. Opening it does not change any receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeneralLink {
    Topic(TopicLinkV2),
    Lead { director: AgentId, lead: AgentId },
}

fn own_child(parent: &AgentId, project: &ProjectResultProvenance) -> bool {
    parent == &project.root_id
        && parent != &project.lead_id
        && ChatBlockKey::valid_transcript_id(&project.lead_id.0)
}

impl Scope {
    fn child_label(&self, child: &AgentId) -> String {
        match self.leads.get(child) {
            Some(name) => display_name(name, "Project lead"),
            None => format!("Child {}", display_name(&child.0, "(unknown ID)")),
        }
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum Activity {
    /// Keep unverified candidates too: a matching loaded ID is not absent
    /// history, and a sibling with the same typed ID makes folding ambiguous.
    Source {
        // User and tool entries without a valid key are still source candidates,
        // so they cannot be selected as ordinary assistant chat blocks.
        key: Option<ChatBlockKey>,
        project: Option<ProjectResultProvenance>,
        notice: Option<CoordinationNotice>,
        topic_candidate: bool,
    },
    Agent {
        key: Option<ChatBlockKey>,
        reply: Option<ProjectReplyContext>,
        topic_candidate: bool,
    },
}

impl Activity {
    fn key(&self) -> Option<&ChatBlockKey> {
        match self {
            Self::Source { key, .. } | Self::Agent { key, .. } => key.as_ref(),
        }
    }

    fn topic_key(&self) -> Option<&ChatBlockKey> {
        match self {
            Self::Source {
                topic_candidate: true,
                ..
            }
            | Self::Agent {
                topic_candidate: true,
                ..
            } => self.key(),
            _ => None,
        }
    }
}

/// The projection is in the per-item cache key. A rename, mode/scope change,
/// or a source loaded/revised elsewhere in the transcript can change this key
/// without changing the assistant row itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Projection {
    Native,
    Source {
        label: String,
        rail: Style,
        raw: bool,
    },
    /// A message authored by the selected agent, with or without an attributed child source.
    Agent {
        label: String,
    },
    Link {
        label: String,
        target: GeneralLink,
    },
    /// A status caption for an intact coordination source, not a link or a receipt.
    CoordinationNotice {
        lead: String,
        kind: CoordinationNoticeKind,
    },
    /// A verified topic reply whose earlier opening already provides the same route.
    LinkedReply,
}

struct TopicRows {
    link: TopicLinkV2,
    opening: Option<ItemId>,
    reply: Option<ItemId>,
    ambiguous: bool,
}

#[derive(Default)]
pub(crate) struct SourceIndex {
    duplicate_keys: HashSet<ItemId>,
    // Reply context carries an untyped source ID. Either source domain can conflict.
    by_id: HashMap<String, Option<ItemId>>,
    topic_operations: HashMap<String, TopicRows>,
}

impl SourceIndex {
    pub fn new(
        activities: &HashMap<ItemId, Activity>,
        topic_links: &HashMap<ChatBlockKey, ChatTopicLinkV2>,
    ) -> Self {
        let mut index = Self::default();
        let mut first = HashMap::new();
        for (&id, activity) in activities {
            let Some(key) = activity.key() else {
                continue;
            };
            if matches!(activity, Activity::Source { .. }) {
                index
                    .by_id
                    .entry(key.id.clone())
                    .and_modify(|source| *source = None)
                    .or_insert(Some(id));
            }
            if let Some(other) = first.insert(key, id) {
                index.duplicate_keys.extend([other, id]);
            }
            if activity.topic_key().is_some()
                && let Some(claim) = topic_links.get(key)
                && claim.key == *key
            {
                let link = &claim.link;
                let rows = index
                    .topic_operations
                    .entry(link.operation_id.clone())
                    .or_insert_with(|| TopicRows {
                        link: link.clone(),
                        opening: None,
                        reply: None,
                        ambiguous: false,
                    });
                let slot = if key.kind == ChatBlockKind::User {
                    &mut rows.opening
                } else {
                    &mut rows.reply
                };
                rows.ambiguous |= slot.replace(id).is_some() || rows.link != *link;
            }
        }
        index
    }

    fn topic(&self, scope: &Scope, id: ItemId, link: &TopicLinkV2) -> Option<bool> {
        let rows = self.topic_operations.get(&link.operation_id)?;
        if rows.ambiguous
            || rows.opening.zip(rows.reply).is_some_and(|(a, b)| a >= b)
            || [rows.opening, rows.reply]
                .into_iter()
                .flatten()
                .any(|row| self.duplicate_keys.contains(&row))
            || link.scope.director_id != scope.root
            // A project origin still needs a live direct lead. A director origin
            // belongs to the verified director alone, even if linked later.
            || link
                .scope
                .lead_id
                .as_ref()
                .is_some_and(|lead| lead == &scope.root || !scope.leads.contains_key(lead))
        {
            return None;
        }
        Some(rows.opening.is_some_and(|opening| opening < id))
    }

    pub fn source<'a>(
        &self,
        parent: &AgentId,
        id: ItemId,
        activity: Option<&'a Activity>,
    ) -> Option<(&'a ChatBlockKey, &'a ProjectResultProvenance)> {
        let Some(Activity::Source {
            key: Some(key),
            project: Some(project),
            ..
        }) = activity
        else {
            return None;
        };
        (!self.duplicate_keys.contains(&id) && own_child(parent, project)).then_some((key, project))
    }

    fn reply_matches(
        &self,
        id: ItemId,
        ctx: &ProjectReplyContext,
        activities: &HashMap<ItemId, Activity>,
    ) -> bool {
        match self.by_id.get(&ctx.source_id) {
            // Independently witnessed replies do not require their source page
            // to be loaded. A conflicting or ambiguous loaded source does not match.
            None => true,
            Some(Some(source)) => {
                *source < id
                    && matches!(activities.get(source),
                Some(Activity::Source { project: Some(project), .. }) if project == &ctx.project)
            }
            Some(None) => false,
        }
    }
}

pub(crate) struct Groups<'a> {
    rails: HashMap<ItemId, Style>,
    index: &'a SourceIndex,
    activities: &'a HashMap<ItemId, Activity>,
    coordination_labels: &'a HashMap<AgentId, String>,
}

impl<'a> Groups<'a> {
    pub fn new(
        scope: Option<&Scope>,
        items: impl Iterator<Item = ItemId>,
        index: &'a SourceIndex,
        activities: &'a HashMap<ItemId, Activity>,
        coordination_labels: &'a HashMap<AgentId, String>,
    ) -> Self {
        let mut groups = Self {
            rails: HashMap::new(),
            index,
            activities,
            coordination_labels,
        };
        if let Some(scope) = scope {
            let mut next = FOAM;
            for id in items {
                if index.source(&scope.root, id, activities.get(&id)).is_some() {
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
        conversation: bool,
        topic_links: &HashMap<ChatBlockKey, ChatTopicLinkV2>,
    ) -> Projection {
        let (Some(scope), Some(activity)) = (scope, activity) else {
            return Projection::Native;
        };
        if conversation
            && !scope.raw
            && let Activity::Source {
                key: Some(key),
                notice: Some(notice),
                ..
            } = activity
            && key.kind == ChatBlockKind::User
            && !self.index.duplicate_keys.contains(&id)
            && notice.director_id == scope.root
            && notice.lead_id != scope.root
            && scope.leads.contains_key(&notice.lead_id)
            && let Some(lead) = self.coordination_labels.get(&notice.lead_id)
        {
            return Projection::CoordinationNotice {
                lead: display_name(lead, &notice.lead_id.0),
                kind: notice.kind,
            };
        }
        if conversation
            && !scope.raw
            && let Some(key) = activity.topic_key()
            && let Some(claim) = topic_links.get(key).filter(|claim| &claim.key == key)
            && let Some(already_linked) = self.index.topic(scope, id, &claim.link)
        {
            return if already_linked {
                Projection::LinkedReply
            } else {
                let origin = claim
                    .link
                    .scope
                    .lead_id
                    .as_ref()
                    .map_or_else(|| "Director".to_owned(), |lead| scope.child_label(lead));
                Projection::Link {
                    label: format!(
                        "Enter Topic · {origin} / {}",
                        display_name(&claim.title, "Discussion")
                    ),
                    target: GeneralLink::Topic(claim.link.clone()),
                }
            };
        }
        match activity {
            Activity::Source { project, .. } => match (self.rails.get(&id), project) {
                (Some(_), Some(project))
                    if conversation && !scope.raw && scope.leads.contains_key(&project.lead_id) =>
                {
                    Projection::Link {
                        // Verified correspondence is not evidence of a finished report.
                        label: format!("Enter Lead · {}", scope.child_label(&project.lead_id)),
                        target: GeneralLink::Lead {
                            director: scope.root.clone(),
                            lead: project.lead_id.clone(),
                        },
                    }
                }
                (Some(&rail), Some(project)) => Projection::Source {
                    label: scope.child_label(&project.lead_id),
                    rail,
                    raw: scope.raw,
                },
                _ => Projection::Native,
            },
            Activity::Agent { reply, .. } => {
                // A project-origin witness does not say whether the director's
                // answer contains a decision, risk, or response to a real owner.
                let mut label = display_name(&scope.director, "Demi");
                if let Some(ctx) = reply
                    && own_child(&scope.root, &ctx.project)
                    && self.index.reply_matches(id, ctx, self.activities)
                {
                    label = format!("{label} · re {}", scope.child_label(&ctx.project.lead_id));
                }
                Projection::Agent { label }
            }
        }
    }
}

pub(crate) fn display_name(name: &str, fallback: &str) -> String {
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
        return correspondence_rows(text, width, gfx);
    };
    let mut rows = Vec::new();
    for envelope in envelopes {
        if !rows.is_empty() {
            rows.push(Row::from(Line::default()));
        }
        // The producer guards literal end tags inside bodies. This layout
        // can restore them because `document` never interprets them as mail.
        let text = envelope.body.replace("<\\/agent-result", "</agent-result");
        rows.extend(correspondence_rows(&text, width, gfx.as_deref_mut()));
    }
    rows
}

/// Render correspondence without reinterpreting tags in its body as senders.
pub(crate) fn correspondence_rows(text: &str, width: usize, gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    let rows = crate::markdown::document(text, width, gfx);
    // Preserve visible data even when Markdown has only hidden definitions.
    if rows.is_empty() {
        literal_rows(text, width)
    } else {
        rows
    }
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

pub(crate) struct RenderedRows {
    pub rows: Vec<Row>,
    /// Physical rows belonging to the message body, excluding its UI label.
    pub body: Range<usize>,
    /// First row of the message heading relative to the item. An All
    /// projection of wait has tool chrome before its child-result heading.
    pub heading: usize,
    /// Terminal columns occupied by the colored rail/gutter, if present.
    pub gutter: Option<Range<usize>>,
}

/// Single terminal-cell disclosure control; not an attention or read marker.
pub const fn fold_marker(collapsed: bool) -> &'static str {
    if collapsed { "▸" } else { "▾" }
}

fn fold_heading(label: &str, collapsed: bool, style: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled(fold_marker(collapsed), theme::MUTED),
        Span::raw(" "),
        Span::styled(label.to_owned(), theme::STRONG.patch(style)),
    ])
}

/// A transcript message heading and rail, shared by projected replies, result
/// sources, and incoming correspondence. Folded bodies aren't rendered at all.
fn message_rows(
    label: &str,
    label_style: Style,
    rail: Style,
    width: usize,
    collapsed: Option<bool>,
    show_marker: bool,
    append_body: impl FnOnce(&mut Vec<Row>, usize),
) -> RenderedRows {
    let indent = rail_indent(width);
    let inner = width - indent;
    let heading = match collapsed.filter(|_| show_marker) {
        Some(collapsed) => fold_heading(label, collapsed, label_style),
        None => Line::from(Span::styled(
            label.to_owned(),
            theme::STRONG.patch(label_style),
        )),
    };
    let mut rows = wrap_rows(heading, inner);
    for row in &mut rows {
        // Heading and rail are UI, never part of the copied message.
        row.copy = CopyRow::default();
    }
    let start = rows.len();
    if collapsed != Some(true) {
        append_body(&mut rows, inner);
    }
    let end = rows.len();
    with_rail(rows, start..end, indent, rail)
}

pub(crate) fn agent_mail_rows(
    name: &str,
    markdown: &str,
    width: usize,
    collapsed: bool,
    show_marker: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> RenderedRows {
    let label = format!("{} · message", display_name(name, "Agent"));
    message_rows(
        &label,
        theme::MUTED,
        DIRECT_RAIL,
        width,
        Some(collapsed),
        show_marker,
        |rows, inner| {
            rows.extend(correspondence_rows(markdown, inner, gfx));
        },
    )
}

pub(crate) fn rows(
    projection: &Projection,
    body: &ItemBody,
    width: usize,
    expanded: bool,
    chat_state: Option<Option<bool>>,
    mut gfx: Option<&mut Gfx<'_>>,
) -> RenderedRows {
    let collapsed = chat_state.map(|state| state.unwrap_or(false));
    let (label, style) = match projection {
        Projection::Source { label, rail, .. } => (label, *rail),
        Projection::Agent { label } => (label, DIRECT_RAIL),
        Projection::Link { label, .. } => {
            let mut row = Row::from(crate::wrap::truncate(
                Line::from(Span::styled(label.clone(), theme::ACCENT)),
                width,
            ));
            row.copy = CopyRow::default();
            return RenderedRows {
                rows: vec![row],
                body: 1..1,
                heading: 0,
                gutter: None,
            };
        }
        Projection::CoordinationNotice { lead, kind } => {
            return coordination_rows(lead, *kind, width);
        }
        Projection::Native | Projection::LinkedReply => unreachable!("not a correspondence row"),
    };
    let label_style = if matches!(projection, Projection::Agent { .. }) {
        theme::MUTED
    } else {
        style
    };
    let all_wait = match (projection, body) {
        (Projection::Source { raw: true, .. }, ItemBody::Tool(tool)) => Some(tool),
        _ => None,
    };
    let label = if all_wait.is_some() {
        format!("{label} · wait result")
    } else {
        label.clone()
    };
    let mut rendered = message_rows(
        &label,
        label_style,
        style,
        width,
        collapsed,
        true,
        |rows, inner| match (projection, body) {
            (
                Projection::Source { raw: false, .. },
                ItemBody::User(text) | ItemBody::Mail(text),
            ) => rows.extend(source_rows(text, inner, gfx)),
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
                for text in text_outputs(tool) {
                    if expanded {
                        rows.extend(literal_rows(text, inner));
                    } else {
                        rows.push(Row::from(crate::wrap::truncate(source_gist(text), inner)));
                    }
                }
            }
            (Projection::Agent { .. }, ItemBody::Assistant(md)) => {
                rows.extend(crate::markdown::document(md, inner, gfx));
            }
            (Projection::Agent { .. }, ItemBody::Image(image)) => {
                rows.extend(graphics::lines(image, inner, gfx));
            }
            _ => {}
        },
    );
    if let Some(tool) = all_wait {
        // Keep the ordinary wait header, even when its child result is
        // folded. It carries no result text and never supplies a marker.
        let indent = rail_indent(width);
        let mut chrome = Row::from(crate::tool::header_with_summary(
            tool,
            width - indent,
            String::new(),
        ));
        chrome.indent(indent);
        rendered.rows.insert(0, chrome);
        rendered.body.start += 1;
        rendered.body.end += 1;
        rendered.heading = 1;
    }
    rendered
}

fn coordination_rows(lead: &str, kind: CoordinationNoticeKind, width: usize) -> RenderedRows {
    let (full, short) = match kind {
        CoordinationNoticeKind::AnsweredOnce => {
            ("Answered once · Space v for details", "Answered · Space v")
        }
        CoordinationNoticeKind::Handback => {
            ("Handed back · Space v for note", "Returned · Space v")
        }
    };
    let status = if Line::raw(full).width() <= width {
        full
    } else {
        short
    };
    let lead = Span::styled(lead.to_owned(), theme::STRONG);
    let status = Span::styled(status, theme::MUTED);
    let inline = Line::from(vec![
        lead.clone(),
        Span::styled(" · ", theme::MUTED),
        status.clone(),
    ]);
    let lines = if inline.width() <= width {
        vec![inline]
    } else {
        // Keep the status and key cue intact at phone widths even for a long lead name.
        vec![Line::from(lead), Line::from(status)]
    };
    let rows: Vec<_> = lines
        .into_iter()
        .map(|line| {
            let mut row = Row::from(crate::wrap::truncate(line, width));
            row.copy = CopyRow::default();
            row
        })
        .collect();
    let end = rows.len();
    RenderedRows {
        rows,
        body: end..end,
        heading: 0,
        gutter: None,
    }
}

pub(crate) fn rail_indent(width: usize) -> usize {
    // Drop the padding before the rail so wide graphemes still fit at width
    // three. At width one the content wins.
    match width {
        0 | 1 => 0,
        2 | 3 => 1,
        _ => 2,
    }
}

pub(crate) fn with_rail(
    mut rows: Vec<Row>,
    body: Range<usize>,
    indent: usize,
    style: Style,
) -> RenderedRows {
    if indent > 0 {
        for row in &mut rows {
            // Don't patch the line or the other spans: Kitty placeholder cells
            // carry the image ID in their indexed foreground color.
            row.indent(indent);
            row.line.spans[0] =
                Span::styled(if indent == 2 { "│ " } else { "│" }, style.not_reversed());
        }
    }
    RenderedRows {
        rows,
        body,
        heading: 0,
        gutter: (indent > 0).then_some(0..indent),
    }
}
