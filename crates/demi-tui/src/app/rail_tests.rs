use super::*;
use crossterm::event::MouseButton::Right;
use demi_protocol::agent::AgentRow;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use serde_json::json;

const HEADER: Position = Position::new(5, 0);
const FIRST_ROW: Position = Position::new(3, 1);
const SECOND_ROW: Position = Position::new(3, 2);

fn row(id: &str, name: &str, role: &str, parent: Option<&str>) -> AgentRow {
    serde_json::from_value(json!({
        "id": id, "name": name, "role": role, "parentId": parent,
        "depth": 0, "harness": "pi", "cwd": "/tmp", "lifecycle": {"state":"running"},
        "status": "idle", "openRequests": 0,
    }))
    .unwrap()
}

fn fixture() -> App {
    App {
        agents: vec![
            row("d", "Project2", "director", None),
            row("w", "worker", "worker", Some("d")),
            row("leaf", "descendant", "worker", Some("w")),
            row("other", "independent", "worker", None),
        ],
        selected: Some("leaf".into()),
        ..App::default()
    }
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn mouse(app: &mut App, kind: MouseEventKind, at: Position, now: Instant) {
    app.mouse_at(kind, at.x, at.y, now);
}

fn click(app: &mut App, at: Position, now: Instant) {
    mouse(app, MouseEventKind::Down(Left), at, now);
    mouse(app, MouseEventKind::Up(Left), at, now);
}

fn double(app: &mut App, at: Position, now: Instant) {
    click(app, at, now);
    click(app, at, now + Duration::from_millis(100));
}

fn single(app: &mut App, at: Position, now: Instant) {
    click(app, at, now);
    app.expire_sidebar_click(now + DOUBLE_CLICK + Duration::from_millis(1));
}

fn assert_label(buf: &Buffer, row: Position, selected: bool) {
    let expected = if selected {
        theme::SELECTED
    } else {
        theme::ACCENT
    };
    let cell = &buf[row];
    assert_eq!(Some(cell.fg), expected.fg);
    assert_eq!(cell.modifier, expected.add_modifier);
}

#[test]
fn wide_sidebar_double_click_has_no_single_click_side_effects() {
    let mut app = fixture();
    app.agents.push(row("peer", "Project10", "director", None));
    app.tree_width = Some(71);
    app.focus = Focus::Input;
    app.editor.set_text("unsent draft");
    let now = Instant::now();
    draw(&mut app, 130, 24);
    click(&mut app, FIRST_ROW, now);
    assert_eq!(app.selected, Some("leaf".into()), "first click waits");
    draw(&mut app, 130, 24); // Production redraws between clicks.
    mouse(
        &mut app,
        MouseEventKind::Down(Left),
        FIRST_ROW,
        now + DOUBLE_CLICK,
    );
    app.expire_sidebar_click(now + DOUBLE_CLICK * 2 - Duration::from_millis(1));
    assert_eq!(
        app.selected,
        Some("leaf".into()),
        "held second press reserves the pair"
    );
    mouse(
        &mut app,
        MouseEventKind::Up(Left),
        FIRST_ROW,
        now + DOUBLE_CLICK * 2,
    );
    let buf = draw(&mut app, 130, 24);
    assert_eq!(app.hit_rects.input_rect.x, WIDTH);
    assert_eq!(buf[FIRST_ROW].symbol(), "P");
    assert_label(&buf, FIRST_ROW, true);
    assert_label(&buf, SECOND_ROW, false);

    // A double-click over the OTHER director must not switch the thread.
    let again = now + Duration::from_secs(2);
    click(&mut app, SECOND_ROW, again);
    click(
        &mut app,
        Position::new(SECOND_ROW.x + 1, SECOND_ROW.y),
        again,
    );
    draw(&mut app, 130, 24);
    assert_eq!(app.hit_rects.tree_rect.width, 71);
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.selected, Some("leaf".into()));
    assert_eq!(app.editor.text(), "unsent draft");
}

#[test]
fn title_empty_and_divider_click_pairs_do_not_require_a_special_glyph() {
    let mut app = fixture();
    let now = Instant::now();
    draw(&mut app, 120, 24);
    let divider = Position::new(app.hit_rects.tree_rect.right() - 1, 5);
    double(&mut app, divider, now);
    assert!(app.rail.collapsed);
    draw(&mut app, 120, 24);
    double(&mut app, HEADER, now);
    assert!(!app.rail.collapsed);
    draw(&mut app, 120, 24);
    double(&mut app, Position::new(18, 10), now);
    assert!(app.rail.collapsed);
    draw(&mut app, 120, 24);
    double(&mut app, Position::new(0, 10), now);
    assert!(!app.rail.collapsed);
    assert_eq!(app.selected, Some("leaf".into()));
    assert!(app.tree_width.is_none());
}

#[test]
fn invalid_pairs_do_not_toggle_or_activate_adjacent_controls() {
    let mut app = fixture();
    let now = Instant::now();
    draw(&mut app, 120, 24);
    click(&mut app, HEADER, now);
    let late = now + DOUBLE_CLICK + Duration::from_millis(1);
    click(&mut app, HEADER, late);
    assert!(!app.rail.collapsed, "expired pair");
    mouse(&mut app, MouseEventKind::Down(Right), HEADER, late);
    mouse(&mut app, MouseEventKind::Up(Right), HEADER, late);
    click(&mut app, HEADER, late);
    assert!(!app.rail.collapsed, "other button interrupted the pair");
    let divider = Position::new(app.hit_rects.tree_rect.right() - 1, 0);
    mouse(&mut app, MouseEventKind::Down(Left), HEADER, late);
    mouse(&mut app, MouseEventKind::Drag(Left), divider, late);
    mouse(&mut app, MouseEventKind::Up(Left), divider, late);
    assert!(app.tree_width.is_none());
    mouse(&mut app, MouseEventKind::Down(Left), HEADER, late);
    mouse(&mut app, MouseEventKind::Up(Left), FIRST_ROW, late);
    assert_eq!(app.selected, Some("leaf".into()));
    single(&mut app, FIRST_ROW, late);
    assert_eq!(app.selected, Some("d".into()), "ordinary row click");
}

#[test]
fn peer_labels_share_selector_even_when_names_have_the_same_prefix() {
    let mut app = fixture();
    app.agents
        .insert(0, row("peer", "Project10", "director", None));
    app.collapsed.insert("d".into());
    let now = Instant::now();
    draw(&mut app, 120, 24);
    double(&mut app, HEADER, now);
    let buf = draw(&mut app, 120, 24);
    for y in [1, 2] {
        let prefix: String = (3..=5).map(|x| buf[(x, y)].symbol()).collect();
        assert_eq!(prefix, "Pro");
    }
    assert_label(&buf, FIRST_ROW, true);
    assert_label(&buf, SECOND_ROW, false);
    single(&mut app, FIRST_ROW, now);
    assert_eq!(
        app.selected,
        Some("leaf".into()),
        "active row leaves descendant focused"
    );
    single(&mut app, Position::new(7, 2), now); // Row padding is clickable.
    assert_eq!(app.selected, Some("peer".into()));
    draw(&mut app, 120, 24);
    single(&mut app, FIRST_ROW, now);
    assert_eq!(
        app.selected,
        Some("leaf".into()),
        "restore descendant on switch"
    );

    // A repaint that changes the ID under a held press invalidates its release.
    draw(&mut app, 120, 24);
    mouse(&mut app, MouseEventKind::Down(Left), SECOND_ROW, now);
    app.agents[0].name = "Earlier".into();
    draw(&mut app, 120, 24);
    mouse(&mut app, MouseEventKind::Up(Left), SECOND_ROW, now);
    app.expire_sidebar_click(now + Duration::from_secs(1));
    assert_eq!(app.selected, Some("leaf".into()));
}

#[test]
fn label_prefixes_count_display_graphemes_and_fit_wide_characters() {
    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }
    let prefix = label("e\u{301}界👩‍💻More", 7);
    assert_eq!(text(&prefix), "e\u{301}界👩‍💻");
    assert_eq!(prefix.width(), 5);
    assert!(label("界界界More", 4).width() <= 4);
    assert_eq!(text(&label("\x1babcde", 7)), "abc");
}

#[test]
fn divider_snap_commits_only_on_release_and_retains_last_drag_width() {
    let mut app = fixture();
    let now = Instant::now();
    draw(&mut app, 150, 24);
    let at = Position::new(app.hit_rects.tree_rect.right() - 1, 5);
    mouse(&mut app, MouseEventKind::Down(Left), at, now);
    mouse(
        &mut app,
        MouseEventKind::Up(Left),
        Position::new(72, 5),
        now,
    );
    draw(&mut app, 150, 24);
    let at = Position::new(72, 5);
    let narrow = Position::new(SNAP_WIDTH - 1, 5);
    mouse(&mut app, MouseEventKind::Down(Left), at, now);
    mouse(&mut app, MouseEventKind::Drag(Left), narrow, now);
    draw(&mut app, 150, 24);
    assert_eq!(app.hit_rects.tree_rect.width, TREE_MIN_WIDTH);
    assert_eq!(app.tree_width, Some(73));
    assert!(!app.rail.collapsed, "crossing threshold is only a preview");
    mouse(&mut app, MouseEventKind::Up(Left), narrow, now);
    assert!(app.rail.collapsed);
    draw(&mut app, 150, 24);
    double(&mut app, SECOND_ROW, now);
    draw(&mut app, 150, 24);
    assert_eq!(app.hit_rects.tree_rect.width, 73);
    assert_eq!(app.selected, Some("leaf".into()));
}

#[test]
fn narrow_layout_keeps_single_press_behavior_and_resize_cancels_the_pair() {
    let mut app = fixture();
    let now = Instant::now();
    draw(&mut app, 120, 24);
    double(&mut app, HEADER, now);
    draw(&mut app, 120, 24);
    click(&mut app, HEADER, now);
    app.terminal_resized();
    draw(&mut app, 80, 24);
    assert_eq!(app.hit_rects.tree_rect.width, 80);
    assert!(app.rail.area.is_empty());
    mouse(&mut app, MouseEventKind::Down(Left), FIRST_ROW, now);
    assert_eq!(app.selected, Some("d".into()));
    assert_eq!(app.focus, Focus::Transcript);
    draw(&mut app, 120, 24);
    click(&mut app, HEADER, now);
    assert!(app.rail.collapsed, "pending click did not survive resize");
    click(&mut app, HEADER, now);
    assert!(!app.rail.collapsed);
}

#[test]
fn short_rail_scrolls_without_selecting_and_keeps_owner_visible_after_insert() {
    let mut app = fixture();
    app.agents.extend((3..=9).map(|n| {
        let name = format!("Project{n}");
        row(&name, &name, "director", None)
    }));
    let now = Instant::now();
    draw(&mut app, 120, 24);
    double(&mut app, HEADER, now);
    draw(&mut app, 120, 6);
    assert_eq!(app.rail.labels.len(), 3);
    mouse(&mut app, MouseEventKind::ScrollDown, FIRST_ROW, now);
    let buf = draw(&mut app, 120, 6);
    assert_eq!(app.selected, Some("leaf".into()));
    assert_label(&buf, FIRST_ROW, false);
    single(&mut app, FIRST_ROW, now);
    assert_eq!(app.selected, Some("Project5".into()));
    draw(&mut app, 120, 9);
    let buf = draw(&mut app, 120, 4);
    assert_eq!(app.rail.labels.len(), 1);
    assert_label(&buf, FIRST_ROW, true);
    app.agents.push(row("earlier", "Earlier", "director", None));
    let buf = draw(&mut app, 120, 4);
    assert_label(&buf, FIRST_ROW, true);
}
