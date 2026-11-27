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
    ReviewNotes,
    NewDirector,
    Inbox,
    Park,
    Kill,
    Remove,
    Resume,
    ResumeAll,
    Board,
    RepoBoards,
    Help,
}

pub(super) struct LeaderBinding {
    key: char,
    /// Whether Control is held; other modifiers don't matter.
    ctrl: bool,
    pub(super) action: LeaderAction,
    label: &'static str,
}

impl LeaderBinding {
    const fn new(key: char, ctrl: bool, action: LeaderAction, label: &'static str) -> Self {
        Self {
            key,
            ctrl,
            action,
            label,
        }
    }

    pub(super) fn matches(&self, key: KeyEvent) -> bool {
        key.code == CrosstermKeyCode::Char(self.key)
            && key.modifiers.contains(KeyModifiers::CONTROL) == self.ctrl
    }

    /// The key as the popup shows it: ` a ` for a single key, `ctrl+r `.
    fn key_label(&self) -> String {
        if self.ctrl {
            format!("ctrl+{} ", self.key)
        } else {
            format!(" {} ", self.key)
        }
    }
}

/// The built-in leader bindings, in popup order. Leader actions live only in
/// the which-key popup, not in help (DESIGN §12).
pub(super) const LEADER: &[LeaderBinding] = &[
    LeaderBinding::new('a', false, LeaderAction::Attach, "attach"),
    LeaderBinding::new('e', false, LeaderAction::Review, "external review"),
    LeaderBinding::new('E', false, LeaderAction::ReviewNotes, "import review notes"),
    LeaderBinding::new('n', false, LeaderAction::NewDirector, "new root"),
    LeaderBinding::new('r', false, LeaderAction::Inbox, "inbox"),
    LeaderBinding::new('s', false, LeaderAction::Park, "park"),
    LeaderBinding::new('x', false, LeaderAction::Kill, "kill"),
    LeaderBinding::new('R', false, LeaderAction::Resume, "resume"),
    LeaderBinding::new('b', false, LeaderAction::Board, "Agent board"),
    LeaderBinding::new('B', false, LeaderAction::RepoBoards, "Repo boards"),
    LeaderBinding::new('r', true, LeaderAction::ResumeAll, "resume all"),
    LeaderBinding::new('?', false, LeaderAction::Help, "help"),
    LeaderBinding::new('d', false, LeaderAction::Remove, "remove"),
];

/// The help overlay's sections. The page step is `PAGE_ROWS` (a test keeps
/// them in step).
const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Anywhere (outside typing)",
        &[
            ("tab, click", "next pane / focus pane"),
            ("space n", "create a named peer director"),
            ("shift+tab", "cycle thinking level"),
            ("i", "type a message"),
            ("r", "focus inbox pane"),
            ("?", "this help"),
            ("ctrl+c", "interrupt agent"),
            ("q", "quit (agents pane)"),
        ],
    ),
    (
        "Agents",
        &[
            ("j/k", "next/prev agent"),
            ("J/K", "next/prev needing input"),
            ("pgup/pgdn", "move 10 agents"),
            ("enter", "fold (narrow: open transcript)"),
            ("h/l, ←/→", "fold/unfold subagents"),
            ("double-click sidebar", "toggle director rail (wide chat)"),
            ("g", "next peer root (restores its selection)"),
        ],
    ),
    (
        "Transcript",
        &[
            ("j/k, pgup/pgdn", "scroll"),
            (",/.", "prev/next expandable row"),
            ("enter/click", "expand/collapse"),
            ("esc", "back to agents (narrow)"),
        ],
    ),
    (
        "Message",
        &[
            ("enter", "send"),
            ("alt+enter", "send follow-up"),
            ("shift+enter, ctrl+j", "new line"),
            ("esc", "normal mode / leave input"),
            ("ctrl+g", "edit in $EDITOR"),
            ("/", "slash commands: ↑/↓ choose, tab complete"),
            ("@", "paths: ↑/↓ choose, tab/enter insert, esc close"),
            ("/model, /thinking + space", "open the picker"),
        ],
    ),
    (
        "Board",
        &[
            ("j/k, ↑/↓", "select or scroll"),
            ("enter", "open repository / thread / More…"),
            ("ctrl+r", "refresh from first page"),
            ("esc", "back / close board"),
        ],
    ),
    (
        "Inbox",
        &[
            ("j/k, enter", "choose/answer"),
            ("y/n", "yes/no"),
            ("x, ctrl+x", "decline"),
            ("alt+←/→", "prev/next request"),
            ("wheel/click", "scroll/select request"),
            ("esc", "return to previous pane"),
        ],
    ),
];

/// Draws the pending space leader's available actions in a floating pane.
pub(super) fn draw_leader(frame: &mut ratatui::Frame<'_>, area: Rect) {
    let width = LEADER_POPUP_WIDTH.min(area.width);
    let height = LEADER_POPUP_HEIGHT.min(area.height);
    if width < 3 || height < 3 {
        return;
    }
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + area.height.saturating_sub(height + 1),
        width,
        height,
    );
    let block = Block::bordered().title(" Leader ");
    let lines: Vec<_> = LEADER
        .chunks(2)
        .map(|row| {
            let mut spans = Vec::new();
            for (column, binding) in row.iter().enumerate() {
                spans.push(Span::styled(binding.key_label(), theme::ACCENT));
                spans.push(if column == 0 && row.len() == 2 {
                    Span::raw(format!("{:<9}", binding.label))
                } else {
                    Span::raw(binding.label)
                });
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).block(block).style(theme::MUTED),
        popup,
    );
}

/// Draws the help overlay and returns the scroll it used: two columns when
/// they fit, otherwise one column that j/k scroll.
pub(super) fn draw_help(frame: &mut ratatui::Frame<'_>, area: Rect, scroll: u16) -> u16 {
    // Two columns sized to their entries when they fit the terminal;
    // otherwise one scrolling column, so no entry is ever clipped.
    let mut lines = [Vec::new(), Vec::new()];
    for (i, (section, keys)) in HELP.iter().enumerate() {
        // Anywhere, Agents and Transcript left; Message and Inbox right.
        let column = usize::from(i >= 3);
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
        let block = Block::bordered().title(" Keys · j/k scroll · esc closes ");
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
        return scroll;
    }
    let (width, height) = (width as u16, height as u16);
    let modal = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let block = Block::bordered().title(" Keys · esc / ? closes ");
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
    0
}
