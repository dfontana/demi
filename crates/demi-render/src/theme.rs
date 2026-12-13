//! Shared TUI palette and semantic styles.
//!
//! These terminal-palette styles belong here so the transcript renderer and
//! TUI editor share the same visual vocabulary. The private editor uses these
//! semantic roles directly and receives only its caller-specific border style.
use ratatui::style::{Color, Modifier, Style};

// Shared display tokens. Tool and agent statuses happen to share some
// glyphs; each keeps its own literal, so one can change without the other.
pub const SELECTED_GLYPH: &str = "›";
pub(crate) const MIDDLE_DOT_SEPARATOR: &str = " · ";
pub(crate) const MIDDLE_DOT_PREFIX: &str = "· ";
pub(crate) const ELLIPSIS: &str = "…";

pub(crate) const TOOL_PENDING_GLYPH: &str = "○";
pub(crate) const TOOL_RUNNING_GLYPH: &str = "◐";
pub(crate) const TOOL_DONE_GLYPH: &str = "✓";
pub(crate) const TOOL_FAILED_GLYPH: &str = "✗";

pub const AGENT_STARTING_GLYPH: &str = "◌";
pub const AGENT_IDLE_GLYPH: &str = "○";
pub const AGENT_THINKING_GLYPH: &str = "◐";
pub const AGENT_TOOL_GLYPH: &str = "⚙";
pub const AGENT_WAITING_INPUT_GLYPH: &str = "?";
pub const AGENT_COMPACTING_GLYPH: &str = "↻";
pub const AGENT_RETRYING_GLYPH: &str = "…";
pub const AGENT_RATE_LIMITED_GLYPH: &str = "⏸";
pub const AGENT_ERROR_GLYPH: &str = "!";

pub const ACCENT_COLOR: Color = Color::Cyan;
pub const ACCENT: Style = Style::new().fg(ACCENT_COLOR);
pub const ATTENTION: Style = Style::new().fg(Color::Yellow);
pub const SELECTED: Style = ACCENT.add_modifier(Modifier::BOLD.union(Modifier::REVERSED));
pub const HIGHLIGHT: Style = Style::new().add_modifier(Modifier::REVERSED);
pub const HIGHLIGHT_BOLD: Style = HIGHLIGHT.add_modifier(Modifier::BOLD);
pub const ERROR: Style = Style::new().fg(Color::Red);
pub const OK: Style = Style::new().fg(Color::Green);
/// Secondary text and idle borders: the theme's foreground, dimmed, which
/// reads on light and dark themes alike (ANSI dark gray does not).
pub const MUTED: Style = Style::new().add_modifier(Modifier::DIM);
/// Bold in the text's own colour: headings, names, table headers.
pub(crate) const STRONG: Style = Style::new().add_modifier(Modifier::BOLD);
/// Tool names.
pub const TOOL_NAME: Style = Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD);
// Rosé Pine Dawn overlay and text for static attention badges.
const DAWN_OVERLAY: Color = Color::Rgb(242, 233, 225);
const DAWN_TEXT: Color = Color::Rgb(87, 82, 121);
pub const FOOTER_BADGE: Style = Style::new().fg(DAWN_TEXT).bg(DAWN_OVERLAY);
/// Green ink against the Normal (cyan) or unfocused (default) rule.
pub const WORK_SWEEP: Style = Style::new().fg(Color::Green);
/// Use the terminal text colour instead when Insert already has a green rule.
pub const WORK_SWEEP_INSERT: Style = Style::new().fg(Color::Reset).add_modifier(Modifier::BOLD);
pub const CODE: Style = ACCENT;
/// The owner's turns and agent names; also the editor's normal-mode label.
pub const OWNER: Style = ACCENT.add_modifier(Modifier::BOLD);
pub const RUNNING: Style = ACCENT;
pub const FAILURE: Style = ERROR;

// Additional named styles used where the visual treatment is intentionally
// distinct from the shared semantic styles above.
pub const ATTENTION_BOLD: Style = ATTENTION.add_modifier(Modifier::BOLD);
pub(crate) const LINK: Style = CODE.add_modifier(Modifier::UNDERLINED);
pub(crate) const TABLE_BORDER: Style = Style::new().fg(Color::DarkGray);
/// The 256-colour neutral gray ramp (#a8a8a8), not ANSI slot 7
/// (`Color::Gray`): themes can map that named slot to a chromatic foreground
/// (e.g. Rosé Pine Dawn).
pub const THINKING: Style = Style::new()
    .fg(Color::Indexed(248))
    .add_modifier(Modifier::DIM.union(Modifier::ITALIC));
pub(crate) const MUTED_ITALIC: Style = MUTED.add_modifier(Modifier::ITALIC);
pub const LIFECYCLE: Style = Style::new().fg(Color::Blue);
/// The theme's own foreground: ANSI dark gray is near-white on some light
/// themes.
pub const INPUT_INACTIVE_BORDER: Style = Style::new().fg(Color::Reset);
pub const EDITOR_SELECT_MODE: Style = ATTENTION.add_modifier(Modifier::BOLD);
pub const EDITOR_JUMP_LABEL: Style = ERROR.add_modifier(Modifier::BOLD);
pub const EDITOR_CURSOR: Style = Style::new()
    .fg(Color::Black)
    .bg(Color::Cyan)
    .add_modifier(Modifier::BOLD)
    .remove_modifier(Modifier::REVERSED);
