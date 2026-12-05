use crossterm::event::{KeyCode as CrosstermKeyCode, KeyEvent, KeyModifiers};
use demi_render::theme;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::{LEADER_POPUP_HEIGHT, LEADER_POPUP_WIDTH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaderAction {
    Attach,
    Review,
    NewDirector,
    Directors,
    Projects,
    Inbox,
    Park,
    Kill,
    Remove,
    Resume,
    ResumeAll,
    Board,
    RepoBoards,
    Issues,
}

pub(super) struct LeaderBinding {
    key: char,
    pub(super) action: LeaderAction,
    label: &'static str,
}

impl LeaderBinding {
    const fn new(key: char, action: LeaderAction, label: &'static str) -> Self {
        Self { key, action, label }
    }

    pub(super) fn matches(&self, key: KeyEvent) -> bool {
        key.code == CrosstermKeyCode::Char(self.key)
            && !key.modifiers.contains(KeyModifiers::CONTROL)
    }
}

/// The built-in leader bindings, in popup order. Leader actions live only in
/// the which-key popup, not in help (DESIGN §12).
pub(super) const LEADER: &[LeaderBinding] = &[
    LeaderBinding::new('a', LeaderAction::Attach, "attach"),
    LeaderBinding::new('e', LeaderAction::Review, "external review"),
    LeaderBinding::new('n', LeaderAction::NewDirector, "new root"),
    LeaderBinding::new('i', LeaderAction::Inbox, "inbox"),
    LeaderBinding::new('r', LeaderAction::Resume, "resume"),
    LeaderBinding::new('R', LeaderAction::ResumeAll, "resume all"),
    LeaderBinding::new('p', LeaderAction::Park, "park"),
    LeaderBinding::new('k', LeaderAction::Kill, "kill"),
    LeaderBinding::new('b', LeaderAction::Board, "Agent board"),
    LeaderBinding::new('B', LeaderAction::RepoBoards, "Repo boards"),
    LeaderBinding::new('l', LeaderAction::Issues, "Issue details"),
    LeaderBinding::new('d', LeaderAction::Remove, "remove"),
    LeaderBinding::new('g', LeaderAction::Directors, "Directors"),
    LeaderBinding::new('w', LeaderAction::Projects, "Projects"),
];

const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Anywhere (outside typing or Board)",
        &[
            ("tab", "next pane"),
            ("esc", "back"),
            ("space", "leader key"),
            ("shift+tab", "cycle thinking level"),
            ("i", "type a message"),
            ("?", "this help"),
            ("ctrl+c", "interrupt agent"),
        ],
    ),
    (
        "Normal mode",
        &[("q", "confirm quit"), ("m", "read the current notice")],
    ),
    (
        "Transcript",
        &[
            ("j/k, ↑/↓", "scroll"),
            (",/.", "prev/next expandable row"),
            ("v", "General: quiet / all activity"),
            ("r", "lead live tail: read New replies"),
        ],
    ),
    (
        "Chat header",
        &[
            ("enter", "open focused chooser"),
            ("j/k, ↑/↓", "select a chat in the chooser"),
            ("←/→", "collapse/expand a Projects branch"),
        ],
    ),
    (
        "Message",
        &[
            ("ctrl+j", "new line"),
            ("ctrl+g", "edit in $EDITOR"),
            ("alt+shift+s, alt+ctrl+s", "stash / restore prompt"),
            ("/", "slash commands: ↑/↓ choose, tab complete"),
            ("@", "paths: ↑/↓ choose, tab insert"),
        ],
    ),
    (
        "Board",
        &[
            ("j/k, ↑/↓", "select or scroll"),
            ("ctrl+r", "refresh from first page"),
        ],
    ),
    (
        "Inbox",
        &[
            ("j/k, ↑/↓", "select request or choice"),
            ("alt+←/→", "prev/next request"),
        ],
    ),
];

/// Draws the pending space leader's available actions in a floating pane.
pub(super) fn draw_leader(frame: &mut ratatui::Frame<'_>, area: Rect, scroll: u16) -> (u16, Rect) {
    let width = LEADER_POPUP_WIDTH.min(area.width);
    let block = Block::bordered().title(" Leader ");
    let rows = |columns| {
        LEADER.chunks(columns).map(|row| {
            let mut spans = Vec::new();
            for (column, binding) in row.iter().enumerate() {
                spans.push(Span::styled(format!(" {} ", binding.key), theme::ACCENT));
                spans.push(if column == 0 && row.len() == 2 {
                    Span::raw(format!("{:<9}", binding.label))
                } else {
                    Span::raw(binding.label)
                });
            }
            Line::from(spans)
        })
    };
    let inner_width = usize::from(width.saturating_sub(2));
    let mut lines: Vec<_> = rows(2).collect();
    let mut height = LEADER_POPUP_HEIGHT;
    if lines.iter().any(|line| line.width() > inner_width) {
        lines = rows(1)
            .flat_map(|line| demi_render::wrap::wrap_line_indent(line, inner_width.max(1), None))
            .collect();
        height = lines.len() as u16 + 2;
    }
    let height = height.min(area.height);
    if width < 3 || height < 3 {
        return (0, Rect::default());
    }
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + area.height.saturating_sub(height + 1),
        width,
        height,
    );
    let max_scroll = (lines.len() as u16).saturating_sub(height - 2);
    let scroll = scroll.min(max_scroll);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(theme::MUTED)
            .scroll((scroll, 0)),
        popup,
    );
    (
        scroll,
        if max_scroll > 0 {
            popup
        } else {
            Rect::default()
        },
    )
}

/// Returns the used offset and the wheel hit area (empty for the static layout).
pub(super) fn draw_help(frame: &mut ratatui::Frame<'_>, area: Rect, scroll: u16) -> (u16, Rect) {
    // Two columns sized to their entries when they fit the terminal;
    // otherwise one scrolling column, so no entry is ever clipped.
    let mut lines = [Vec::new(), Vec::new()];
    for (i, (section, keys)) in HELP.iter().enumerate() {
        // Anywhere and Transcript left; header, message, Board and Inbox right.
        let column = usize::from(i >= 2);
        lines[column].push(Line::from(*section).bold());
        for (key, what) in *keys {
            lines[column].push(Line::from(vec![
                Span::styled(format!("  {key}  "), theme::ACCENT),
                Span::raw(*what),
            ]));
        }
    }
    let column_width = |lines: &[Line<'_>]| lines.iter().map(Line::width).max().unwrap_or(0);
    let mut widths = [column_width(&lines[0]), column_width(&lines[1])];
    // Borders plus one column of gap between the two columns. When the
    // columns don't fit side by side, each takes half and wraps.
    if widths[0] + widths[1] + 3 > area.width as usize {
        let half = (area.width as usize).saturating_sub(3) / 2;
        widths = [half, half];
        for (column, width) in lines.iter_mut().zip(widths) {
            *column = std::mem::take(column)
                .into_iter()
                .flat_map(|line| {
                    // A wrapped description continues under itself.
                    let indent = (line.spans.len() > 1).then(|| line.spans[0].width());
                    demi_render::wrap::wrap_line_indent(line, width.max(1), indent)
                })
                .collect();
        }
    }
    let width = widths[0] + widths[1] + 3;
    let height = lines[0].len().max(lines[1].len()) + 2;
    if width > area.width as usize || height > area.height as usize {
        let modal = Rect::new(area.x, area.y, area.width, area.height);
        let block = Block::bordered().title(" Keys · j/k scroll ");
        let inner = block.inner(modal);
        let mut lines = Vec::new();
        for (section, keys) in HELP {
            lines.push(Line::from(*section).bold());
            for (key, what) in *keys {
                let key = Span::styled(format!(" {key} "), theme::ACCENT);
                // Too long for one row: the description goes on its own.
                if key.width() + Span::raw(*what).width() > inner.width as usize {
                    lines.push(Line::from(key));
                    lines.push(Line::from(format!("     {what}")));
                } else {
                    lines.push(Line::from(vec![key, Span::raw(*what)]));
                }
            }
        }
        // Wrap here rather than in the paragraph, so the scroll limit counts
        // the rows actually drawn and the last entries stay reachable.
        let lines: Vec<_> = lines
            .into_iter()
            .flat_map(|line| {
                demi_render::wrap::wrap_line_indent(line, (inner.width as usize).max(1), None)
            })
            .collect();
        let scroll = scroll.min((lines.len() as u16).saturating_sub(inner.height));
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(lines).block(block).scroll((scroll, 0)),
            modal,
        );
        return (scroll, modal);
    }
    let (width, height) = (width as u16, height as u16);
    let modal = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let block = Block::bordered().title(" Keys ");
    let inner = block.inner(modal);
    frame.render_widget(Clear, modal);
    frame.render_widget(block, modal);
    let columns = Layout::horizontal([
        Constraint::Length(widths[0] as u16 + 1),
        Constraint::Length(widths[1] as u16),
    ])
    .split(inner);
    for (area, lines) in columns.iter().zip(lines) {
        frame.render_widget(Paragraph::new(lines), *area);
    }
    (0, Rect::default())
}
