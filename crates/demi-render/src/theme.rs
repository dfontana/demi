//! Shared TUI palette and semantic styles.
//!
//! These terminal-palette styles belong here so the transcript renderer and
//! the TUI use the same visual vocabulary. `demi-editor` stays independent of
//! this crate: the TUI maps the editor-specific subset into `EditorStyles`.
use ratatui::style::{Color, Modifier, Style};

// Shared display tokens. The tool and agent statuses use matching glyphs for
// different states, so keep their semantic names distinct even when aliased.
pub const SELECTED_GLYPH: &str = "›";
pub const MIDDLE_DOT_SEPARATOR: &str = " · ";
pub const MIDDLE_DOT_PREFIX: &str = "· ";
pub const ELLIPSIS: &str = "…";
pub const TOOL_PENDING_GLYPH: &str = "○";
pub const AGENT_IDLE_GLYPH: &str = TOOL_PENDING_GLYPH;
pub const TOOL_RUNNING_GLYPH: &str = "◐";
pub const AGENT_THINKING_GLYPH: &str = TOOL_RUNNING_GLYPH;

pub const ACCENT: Style = Style::new().fg(Color::Cyan);
pub const ATTENTION: Style = Style::new().fg(Color::Yellow);
pub const SELECTED: Style = ACCENT.add_modifier(Modifier::BOLD.union(Modifier::REVERSED));
pub const HIGHLIGHT: Style = Style::new().add_modifier(Modifier::REVERSED);
pub const HIGHLIGHT_BOLD: Style = HIGHLIGHT.add_modifier(Modifier::BOLD);
pub const ERROR: Style = Style::new().fg(Color::Red);
pub const OK: Style = Style::new().fg(Color::Green);
pub const MUTED: Style = Style::new().add_modifier(Modifier::DIM);
pub const TOOL_NAME: Style = Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD);
pub const CODE: Style = ACCENT;
pub const OWNER: Style = ACCENT.add_modifier(Modifier::BOLD);
pub const RUNNING: Style = ACCENT;
pub const FAILURE: Style = ERROR;

// Additional named styles used where the visual treatment is intentionally
// distinct from the shared semantic styles above.
pub const ATTENTION_BOLD: Style = ATTENTION.add_modifier(Modifier::BOLD);
pub const LINK: Style = CODE.add_modifier(Modifier::UNDERLINED);
pub const TABLE_BORDER: Style = Style::new().fg(Color::DarkGray);
pub const THINKING: Style = Style::new()
    .fg(Color::Indexed(248))
    .add_modifier(Modifier::DIM.union(Modifier::ITALIC));
pub const MUTED_ITALIC: Style = MUTED.add_modifier(Modifier::ITALIC);
pub const MAIL_PULSE: Style = Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD);
pub const LIFECYCLE: Style = Style::new().fg(Color::Blue);
pub const INPUT_INACTIVE_BORDER: Style = Style::new().fg(Color::Reset);
pub const EDITOR_NORMAL_MODE: Style = ACCENT.add_modifier(Modifier::BOLD);
pub const EDITOR_SELECT_MODE: Style = ATTENTION.add_modifier(Modifier::BOLD);
pub const EDITOR_JUMP_LABEL: Style = ERROR.add_modifier(Modifier::BOLD);
pub const EDITOR_CURSOR: Style = Style::new()
    .fg(Color::Black)
    .bg(Color::Cyan)
    .add_modifier(Modifier::BOLD)
    .remove_modifier(Modifier::REVERSED);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_tokens_preserve_the_existing_glyphs_and_separators() {
        assert_eq!(SELECTED_GLYPH, "›");
        assert_eq!(MIDDLE_DOT_SEPARATOR, " · ");
        assert_eq!(MIDDLE_DOT_PREFIX, "· ");
        assert_eq!(ELLIPSIS, "…");
        assert_eq!(TOOL_PENDING_GLYPH, "○");
        assert_eq!(AGENT_IDLE_GLYPH, "○");
        assert_eq!(TOOL_RUNNING_GLYPH, "◐");
        assert_eq!(AGENT_THINKING_GLYPH, "◐");
    }

    #[test]
    fn semantic_palette_matches_the_existing_terminal_styles() {
        assert_eq!(ACCENT, Style::new().fg(Color::Cyan));
        assert_eq!(ATTENTION, Style::new().fg(Color::Yellow));
        assert_eq!(
            SELECTED,
            ACCENT.add_modifier(Modifier::BOLD | Modifier::REVERSED)
        );
        assert_eq!(HIGHLIGHT, Style::new().add_modifier(Modifier::REVERSED));
        assert_eq!(
            HIGHLIGHT_BOLD,
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        );
        assert_eq!(ERROR, Style::new().fg(Color::Red));
        assert_eq!(OK, Style::new().fg(Color::Green));
        assert_eq!(MUTED, Style::new().add_modifier(Modifier::DIM));
        assert_eq!(
            TOOL_NAME,
            Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD)
        );
        assert_eq!(CODE, ACCENT);
        assert_eq!(OWNER, ACCENT.add_modifier(Modifier::BOLD));
        assert_eq!(RUNNING, ACCENT);
        assert_eq!(FAILURE, ERROR);
        assert_eq!(ATTENTION_BOLD, ATTENTION.add_modifier(Modifier::BOLD));
        assert_eq!(LINK, CODE.add_modifier(Modifier::UNDERLINED));
        assert_eq!(TABLE_BORDER, Style::new().fg(Color::DarkGray));
        assert_eq!(
            THINKING,
            Style::new()
                .fg(Color::Indexed(248))
                .add_modifier(Modifier::DIM | Modifier::ITALIC)
        );
        assert_eq!(MUTED_ITALIC, MUTED.add_modifier(Modifier::ITALIC));
        assert_eq!(
            MAIL_PULSE,
            Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD)
        );
        assert_eq!(LIFECYCLE, Style::new().fg(Color::Blue));
        assert_eq!(INPUT_INACTIVE_BORDER, Style::new().fg(Color::Reset));
        assert_eq!(EDITOR_NORMAL_MODE, ACCENT.add_modifier(Modifier::BOLD));
        assert_eq!(EDITOR_SELECT_MODE, ATTENTION.add_modifier(Modifier::BOLD));
        assert_eq!(EDITOR_JUMP_LABEL, ERROR.add_modifier(Modifier::BOLD));
        assert_eq!(
            EDITOR_CURSOR,
            Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .remove_modifier(Modifier::REVERSED)
        );
    }
}
