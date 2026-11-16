// Shared by the in-crate unit tests and the integration tests.
use ratatui::text::Line;

pub fn plain_lines(lines: &[Line<'_>]) -> Vec<String> {
    lines.iter().map(ToString::to_string).collect()
}

pub fn plain(lines: &[Line<'_>]) -> String {
    plain_lines(lines).join("\n")
}
