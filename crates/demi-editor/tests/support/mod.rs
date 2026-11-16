//! Shared by the editor's integration tests.

use demi_editor::{Editor, EditorStyles, Key, Outcome};
use ratatui::style::{Color, Modifier, Style};

/// Distinct styles for asserting what the widget paints. The editor has no
/// palette of its own; the TUI supplies its theme the same way.
pub fn editor_styles(border: Color) -> EditorStyles {
    EditorStyles {
        border: Style::new().fg(border),
        insert_mode: Style::new().add_modifier(Modifier::DIM),
        normal_mode: Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        select_mode: Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        selection: Style::new().add_modifier(Modifier::REVERSED),
        jump_label: Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        cursor: Style::new()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    }
}

/// Types `text` one key at a time.
pub fn chars(editor: &mut Editor, text: &str) {
    for ch in text.chars() {
        assert_eq!(editor.handle_key(Key::char(ch)), Outcome::Handled);
    }
}
