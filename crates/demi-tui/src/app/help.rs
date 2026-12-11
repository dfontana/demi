use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_render::theme;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::{LEADER_POPUP_WIDTH, TreeOperation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaderMenu {
    Root,
    Operations,
    Boards,
    Tree,
}

#[derive(Clone, Copy)]
pub(super) struct LeaderState {
    pub(super) menu: LeaderMenu,
    pub(super) deadline: Instant,
    pub(super) scroll: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaderAction {
    Open(LeaderMenu),
    Attach,
    Review,
    NewDirector,
    Directors,
    Projects,
    Inbox,
    Park,
    Wake,
    Kill,
    Delete,
    Resume,
    Tree(TreeOperation),
    Board,
    RepoBoards,
    Issues,
    Artifacts,
}

struct LeaderBinding {
    key: char,
    action: LeaderAction,
    label: &'static str,
}

impl LeaderBinding {
    const fn new(key: char, action: LeaderAction, label: &'static str) -> Self {
        Self { key, action, label }
    }
}

impl LeaderMenu {
    fn title(self) -> &'static str {
        match self {
            Self::Root => " Leader ",
            Self::Operations => " Space o · Operations ",
            Self::Boards => " Space b · Boards ",
            Self::Tree => " Space t · Tree ",
        }
    }

    // Display and dispatch share the same entries. The separate help overlay
    // documents direct keys, not the actions discoverable here.
    fn bindings(self) -> &'static [LeaderBinding] {
        use LeaderAction as Action;
        use LeaderBinding as Binding;

        const ROOT: &[Binding] = &[
            Binding::new('o', Action::Open(LeaderMenu::Operations), "Operations"),
            Binding::new('b', Action::Open(LeaderMenu::Boards), "Boards"),
            Binding::new('t', Action::Open(LeaderMenu::Tree), "Tree"),
            Binding::new('a', Action::Artifacts, "Artifacts"),
            Binding::new('e', Action::Review, "external review"),
            Binding::new('n', Action::NewDirector, "new root"),
            Binding::new('i', Action::Inbox, "inbox"),
            Binding::new('r', Action::Resume, "resume"),
            Binding::new('l', Action::Issues, "Issue details"),
            Binding::new('g', Action::Directors, "Directors"),
            Binding::new('w', Action::Projects, "Projects"),
        ];
        const OPERATIONS: &[Binding] = &[
            Binding::new('a', Action::Attach, "Attach"),
            Binding::new('p', Action::Park, "Park"),
            Binding::new('P', Action::Wake, "Wake"),
            Binding::new('k', Action::Kill, "Kill"),
            Binding::new('d', Action::Delete, "Delete"),
        ];
        const BOARDS: &[Binding] = &[
            Binding::new('a', Action::Board, "Agent boards"),
            Binding::new('r', Action::RepoBoards, "Repo boards"),
        ];
        const TREE: &[Binding] = &[
            Binding::new('r', Action::Tree(TreeOperation::Resume), "Resume tree"),
            Binding::new(
                'x',
                Action::Tree(TreeOperation::Interrupt),
                "Interrupt tree",
            ),
            Binding::new('c', Action::Tree(TreeOperation::Compact), "Compact tree"),
            Binding::new('P', Action::Tree(TreeOperation::Park), "Park tree"),
            Binding::new('p', Action::Tree(TreeOperation::Unpark), "Unpark tree"),
        ];
        match self {
            Self::Root => ROOT,
            Self::Operations => OPERATIONS,
            Self::Boards => BOARDS,
            Self::Tree => TREE,
        }
    }

    pub(super) fn accepts(self, key: KeyEvent) -> bool {
        // Report a retired or unknown uppercase root binding as unknown.
        // No lowercase binding can match a shifted event.
        key.kind == KeyEventKind::Press
            && (key.modifiers.is_empty()
                || (self == Self::Root
                    && key.modifiers == KeyModifiers::SHIFT
                    && matches!(key.code, KeyCode::Char('A'..='Z')))
                || (matches!(self, Self::Operations | Self::Tree)
                    && key.modifiers == KeyModifiers::SHIFT
                    && matches!(key.code, KeyCode::Char('p' | 'P'))))
    }

    pub(super) fn action(self, key: KeyEvent) -> Option<LeaderAction> {
        // A CSI-u Shift+p may report the base key, unlike literal P.
        let code = if matches!(self, Self::Operations | Self::Tree)
            && key.code == KeyCode::Char('p')
            && key.modifiers == KeyModifiers::SHIFT
        {
            KeyCode::Char('P')
        } else {
            key.code
        };
        self.bindings()
            .iter()
            .find(|binding| code == KeyCode::Char(binding.key))
            .map(|binding| binding.action)
    }
}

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
            (",/.", "prev/next message or tool"),
            ("v", "Quiet / All"),
            ("enter", "mark selected message read/unread; expand tools"),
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

/// Draws only the active leader menu in a floating pane.
pub(super) fn draw_leader(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    leader: LeaderState,
) -> (u16, Rect) {
    let width = LEADER_POPUP_WIDTH.min(area.width);
    let block = Block::bordered().title(leader.menu.title());
    let rows = |columns| {
        leader.menu.bindings().chunks(columns).map(|row| {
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
    if lines.iter().any(|line| line.width() > inner_width) {
        lines = rows(1)
            .flat_map(|line| demi_render::wrap::wrap_line_indent(line, inner_width.max(1), None))
            .collect();
    }
    let height = (lines.len() as u16 + 2).min(area.height);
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
    let scroll = leader.scroll.min(max_scroll);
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
