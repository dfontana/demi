use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaderAction {
    Attach,
    Inbox,
    Park,
    Kill,
    Resume,
    ResumeAll,
    Help,
}

pub(super) struct LeaderBinding {
    /// Key code and whether Control is present (other modifiers don't matter).
    pub(super) trigger: (CrosstermKeyCode, bool),
    pub(super) action: LeaderAction,
    popup_key: &'static str,
    popup_label: &'static str,
    pub(super) help_key: &'static str,
    pub(super) help_label: &'static str,
}

/// The built-in leader bindings, in popup and help order. Popup key padding
/// preserves the compact two-column layout; help has room for fuller wording.
pub(super) const LEADER: &[LeaderBinding] = &[
    LeaderBinding {
        trigger: (CrosstermKeyCode::Char('a'), false),
        action: LeaderAction::Attach,
        popup_key: " a ",
        popup_label: "attach",
        help_key: "space a",
        help_label: "attach",
    },
    LeaderBinding {
        trigger: (CrosstermKeyCode::Char('r'), false),
        action: LeaderAction::Inbox,
        popup_key: " r ",
        popup_label: "inbox",
        help_key: "space r",
        help_label: "inbox",
    },
    LeaderBinding {
        trigger: (CrosstermKeyCode::Char('s'), false),
        action: LeaderAction::Park,
        popup_key: " s ",
        popup_label: "park",
        help_key: "space s",
        help_label: "park",
    },
    LeaderBinding {
        trigger: (CrosstermKeyCode::Char('x'), false),
        action: LeaderAction::Kill,
        popup_key: " x ",
        popup_label: "kill",
        help_key: "space x, then y",
        help_label: "kill (confirm; parked: stop)",
    },
    LeaderBinding {
        trigger: (CrosstermKeyCode::Char('R'), false),
        action: LeaderAction::Resume,
        popup_key: " R ",
        popup_label: "resume",
        help_key: "space R",
        help_label: "resume",
    },
    LeaderBinding {
        trigger: (CrosstermKeyCode::Char('r'), true),
        action: LeaderAction::ResumeAll,
        popup_key: "ctrl+r",
        popup_label: " resume all",
        help_key: "space ctrl+r",
        help_label: "resume all",
    },
    LeaderBinding {
        trigger: (CrosstermKeyCode::Char('?'), false),
        action: LeaderAction::Help,
        popup_key: " ? ",
        popup_label: "help",
        help_key: "space ?",
        help_label: "this help",
    },
];

pub(super) type HelpSection = (&'static str, Vec<(&'static str, String)>);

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
                spans.push(Span::styled(binding.popup_key, theme::ACCENT));
                spans.push(if column == 0 && row.len() == 2 {
                    Span::raw(format!("{:<9}", binding.popup_label))
                } else {
                    Span::raw(binding.popup_label)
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
        // Anywhere, Agents and Transcript left; Message, Inbox and Leader right.
        let column = usize::from(i >= 3);
        lines[column].push(Line::from(*section).bold());
        for (key, what) in keys {
            lines[column].push(Line::from(vec![
                Span::styled(format!("  {key}  "), theme::ACCENT),
                Span::raw(what.as_str()),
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
        for (section, keys) in HELP.iter() {
            lines.push(Line::from(*section).bold());
            for (key, what) in keys {
                let key = Span::styled(format!(" {key} "), theme::ACCENT);
                // Too long for one row: the description goes on its own.
                if key.width() + Span::raw(what.as_str()).width() > inner.width as usize {
                    lines.push(Line::from(key));
                    lines.push(Line::from(format!("     {what}")));
                } else {
                    lines.push(Line::from(vec![key, Span::raw(what.as_str())]));
                }
            }
        }
        let scroll = scroll.min((lines.len() as u16).saturating_sub(inner.height));
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(lines)
                .block(block)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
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
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(widths[0] as u16 + 1),
            Constraint::Length(widths[1] as u16),
        ])
        .split(inner);
    for (area, lines) in columns.iter().zip(lines) {
        frame.render_widget(Paragraph::new(lines), *area);
    }
    0
}
