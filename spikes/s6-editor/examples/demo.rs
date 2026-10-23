//! Interactive demo: `cargo run --example demo`. Enter sends, alt+enter follow-up,
//! ctrl+g edits in $EDITOR, Escape in Normal quits.
use std::io::Write;

use demi_editor_spike::widget::EditorView;
use demi_editor_spike::{Editor, Outcome};
use ratatui::crossterm::event::{self, Event};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Color;
use ratatui::widgets::{Block, Paragraph};

fn main() -> std::io::Result<()> {
    let mut term = ratatui::init();
    let mut ed = Editor::new("");
    let mut log: Vec<String> = Vec::new();
    loop {
        term.draw(|f| {
            let view = EditorView { editor: &ed, border: Color::Blue };
            let h = view.desired_height(f.area().width, 8);
            let [top, bottom] = Layout::vertical([Constraint::Min(1), Constraint::Length(h)]).areas(f.area());
            f.render_widget(Paragraph::new(log.join("\n")).block(Block::bordered().title("sent")), top);
            if let Some(pos) = view.render_with_cursor(bottom, f.buffer_mut()) {
                f.set_cursor_position(pos);
            }
        })?;
        let Event::Key(key) = event::read()? else { continue };
        match ed.handle_key(key) {
            Outcome::Submit(kind) => {
                log.push(format!("{kind:?}: {}", ed.text()));
                ed.clear();
            }
            Outcome::Escape => break,
            Outcome::Yank(s) => log.push(format!("yank: {s:?}")),
            Outcome::ExternalEditor => {
                ratatui::restore();
                let path = std::env::temp_dir().join("demi-editor-spike.md");
                std::fs::File::create(&path)?.write_all(ed.text().as_bytes())?;
                let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
                let _ = std::process::Command::new(editor).arg(&path).status();
                ed.set_text(std::fs::read_to_string(&path)?.trim_end_matches('\n'));
                term = ratatui::init();
                term.clear()?;
            }
            Outcome::Handled | Outcome::Ignored => {}
        }
    }
    ratatui::restore();
    Ok(())
}
