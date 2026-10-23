//! Size baseline: ratatui + crossterm only, no helix-core.
use ratatui::widgets::{Block, Paragraph};
fn main() -> std::io::Result<()> {
    let mut t = ratatui::init();
    t.draw(|f| f.render_widget(Paragraph::new("baseline").block(Block::bordered()), f.area()))?;
    let _ = ratatui::crossterm::event::read();
    ratatui::restore();
    Ok(())
}
