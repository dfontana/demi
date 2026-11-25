use crate::editor::{Editor, Outcome};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub fn chars(editor: &mut Editor, text: &str) {
    for ch in text.chars() {
        assert_eq!(editor.handle_key(key(KeyCode::Char(ch))), Outcome::Handled);
    }
}
