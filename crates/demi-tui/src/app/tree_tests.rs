//! Tree layout at every width: long, Unicode and deeply nested names never
//! push the status columns out of line or off-screen.

use super::super::{App, Focus, LinkState};
use demi_protocol::agent::AgentRow;
use demi_protocol::ids::AgentId;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Span;
use serde_json::{Value, json};

const STATUS_GLYPHS: [&str; 5] = ["○", "◐", "⚙", "!", "⏸"];

fn agent(id: &str, name: &str, parent: Option<&str>, extra: Value) -> AgentRow {
    let mut v = json!({"id":id,"name":name,"role":"worker","depth":0,"parentId":parent,
        "harness":"pi","cwd":"/tmp","lifecycle":{"state":"running"},"status":"idle",
        "openRequests":0});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(v).unwrap()
}

fn usage(percent: f32, cost: f64) -> Value {
    json!({"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"costUsd":cost,"at":1,
        "context":{"window":200000,"percent":percent}})
}

/// A director with 23 workers (long, Unicode and short names, some with
/// questions and usage) and a chain nested eight deep.
fn crowded() -> Vec<AgentRow> {
    let mut agents = vec![agent(
        "d",
        "Demi",
        None,
        json!({"role":"director","status":"thinking","usage":usage(41.0, 3.5)}),
    )];
    let names = [
        "refactor-the-authentication-middleware-and-session-store",
        "日本語のとても長いエージェントの名前",
        "w3",
        "emoji-🚀-rocket-launch-coordinator-with-a-long-tail",
        "backend-impl",
        "backend-tests",
    ];
    for i in 0..23 {
        let name = names.get(i).map_or_else(
            || format!("worker-{i:02}-with-a-fairly-long-name"),
            |n| (*n).into(),
        );
        let status = ["idle", "thinking", "tool"][i % 3];
        let mut extra = json!({"status":status});
        if i % 2 == 0 {
            extra["usage"] = usage(i as f32 * 4.0, i as f64 * 0.75);
        }
        if i % 4 == 1 {
            extra["openRequests"] = json!(i % 7 + 1);
        }
        agents.push(agent(&format!("w{i}"), &name, Some("d"), extra));
    }
    let mut parent = "w0".to_owned();
    for level in 0..8 {
        let id = format!("deep{level}");
        agents.push(agent(
            &id,
            &format!("nested-level-{level}-subagent"),
            Some(&parent),
            json!({"status":"tool","openRequests":1,"usage":usage(9.0, 0.1)}),
        ));
        parent = id;
    }
    agents
}

fn app(agents: Vec<AgentRow>, selected: &str) -> App {
    App {
        agents,
        selected: Some(selected.into()),
        link: LinkState {
            connected: true,
            ..LinkState::default()
        },
        focus: Focus::Tree,
        ..App::default()
    }
}

fn peer_roots() -> Vec<AgentRow> {
    vec![
        agent("thread-10", "Thread 10", None, json!({"role":"director"})),
        agent("worker-10", "worker 10", Some("thread-10"), json!({})),
        agent("thread-2", "Thread 2", None, json!({"role":"director"})),
        agent("worker-2", "worker 2", Some("thread-2"), json!({})),
    ]
}

#[test]
fn peer_thread_switch_uses_natural_root_order_and_restores_each_selection() {
    let mut app = app(peer_roots(), "worker-2");
    app.select_director_thread(&AgentId::from("thread-2"));
    assert_eq!(
        app.selected,
        Some("worker-2".into()),
        "same-root click preserves descendant"
    );

    app.focus_director();
    assert_eq!(
        app.selected,
        Some("thread-10".into()),
        "natural ordering advances 2 → 10"
    );
    app.selected = Some("worker-10".into());
    app.focus_director();
    assert_eq!(
        app.selected,
        Some("worker-2".into()),
        "switching back restores thread 2's selection"
    );

    app.select_director_thread(&AgentId::from("thread-10"));
    assert_eq!(
        app.selected,
        Some("worker-10".into()),
        "explicit switching restores thread 10's selection"
    );
}

#[test]
fn native_selection_changes_are_remembered_when_leaving_a_root() {
    let mut app = app(peer_roots(), "worker-2");
    app.sync_editor_agent();
    app.selected = Some("thread-10".into());
    app.sync_editor_agent();

    app.select_director_thread(&AgentId::from("thread-2"));
    assert_eq!(app.selected, Some("worker-2".into()));
}

#[test]
fn one_root_g_still_focuses_the_primary_director() {
    let mut app = app(
        vec![
            agent("root", "Demi", None, json!({"role":"director"})),
            agent("worker", "worker", Some("root"), json!({})),
        ],
        "worker",
    );
    app.focus_director();
    assert_eq!(app.selected, Some("root".into()));
}

/// Draws the whole TUI; returns the buffer and the tree pane.
fn draw(app: &mut App, width: u16, height: u16) -> (Buffer, Rect) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let tree = app.hit_rects.tree_rect;
    assert!(tree.width > 0, "{width}x{height}: the tree must be drawn");
    (terminal.backend().buffer().clone(), tree)
}

fn cell(buffer: &Buffer, x: u16, y: u16) -> &str {
    buffer[(x, y)].symbol()
}

/// A buffer row as text, skipping the cell a wide character covers.
fn text(buffer: &Buffer, area: Rect, y: u16) -> String {
    let mut out = String::new();
    let mut x = area.left();
    while x < area.right() {
        let symbol = cell(buffer, x, y);
        out.push_str(symbol);
        x += Span::raw(symbol).width().max(1) as u16;
    }
    out
}

struct Drawn {
    /// Inner tree rows as text.
    rows: Vec<String>,
    /// Per row: the status glyph's column, the `%` column and the column of
    /// the cost's last digit.
    glyph_x: Vec<u16>,
    percent_x: Vec<u16>,
    cost_end_x: Vec<u16>,
    inner: Rect,
    bottom: String,
}

fn drawn(app: &mut App, width: u16, height: u16) -> Drawn {
    let (buffer, tree) = draw(app, width, height);
    let inner = Rect::new(
        tree.x + 1,
        tree.y + 1,
        tree.width.saturating_sub(2),
        tree.height.saturating_sub(2),
    );
    let mut out = Drawn {
        rows: Vec::new(),
        glyph_x: Vec::new(),
        percent_x: Vec::new(),
        cost_end_x: Vec::new(),
        inner,
        bottom: text(&buffer, tree, tree.bottom() - 1),
    };
    for y in inner.top()..inner.bottom() {
        let row = text(&buffer, inner, y);
        if row.trim().is_empty() {
            continue;
        }
        let at = |want: &dyn Fn(&str) -> bool| -> Vec<u16> {
            (inner.left()..inner.right())
                .filter(|&x| want(cell(&buffer, x, y)))
                .collect()
        };
        let glyphs = at(&|s| STATUS_GLYPHS.contains(&s));
        assert_eq!(
            glyphs.len(),
            1,
            "{width}: one status glyph per row: {row:?}"
        );
        out.glyph_x.push(glyphs[0]);
        out.percent_x.extend(at(&|s| s == "%"));
        if let Some(&dollar) = at(&|s| s == "$").first() {
            let end = (dollar..inner.right())
                .take_while(|&x| cell(&buffer, x, y) != " ")
                .last()
                .unwrap();
            out.cost_end_x.push(end);
        }
        // Nothing spills into the right border.
        assert_eq!(cell(&buffer, tree.right() - 1, y), "│", "{width}: {row:?}");
        // A question badge ends flush against the border.
        if row.contains(" ?") {
            let last = cell(&buffer, inner.right() - 1, y);
            assert!(
                last.chars().all(|c| c.is_ascii_digit()) && !last.is_empty(),
                "{width}: the badge must end the row: {row:?}"
            );
        }
        out.rows.push(row);
    }
    out
}

fn all_equal(xs: &[u16]) -> bool {
    xs.windows(2).all(|w| w[0] == w[1])
}

/// Every width the owner hits: phone portrait and landscape over SSH (the
/// stacked layout), the narrowest side-by-side split and a wide kitty.
const WIDTHS: [u16; 9] = [28, 36, 44, 60, 91, 92, 126, 150, 220];

#[test]
fn status_columns_stay_aligned_and_visible_at_every_width() {
    for width in WIDTHS {
        let mut app = app(crowded(), "w0");
        let drawn = drawn(&mut app, width, 60);
        if std::env::var_os("DEMI_TREE_DUMP").is_some() {
            eprintln!("{width}:\n{}\n{}", drawn.rows.join("\n"), drawn.bottom);
        }
        assert_eq!(drawn.rows.len(), 32, "{width}: {:#?}", drawn.rows);
        assert!(
            all_equal(&drawn.glyph_x)
                && all_equal(&drawn.percent_x)
                && all_equal(&drawn.cost_end_x),
            "{width} columns: misaligned glyphs {:?}, % {:?}, $ {:?}\n{:#?}",
            drawn.glyph_x,
            drawn.percent_x,
            drawn.cost_end_x,
            drawn.rows
        );
        // Every question badge stays visible, deep rows included.
        let badges = drawn.rows.iter().filter(|r| r.contains(" ?")).count();
        assert_eq!(badges, 6 + 8, "{width}: {:#?}", drawn.rows);
        // A column shows on every row that has a value, or on none.
        assert!(matches!(drawn.cost_end_x.len(), 0 | 21), "{width}");
        assert!(matches!(drawn.percent_x.len(), 0 | 21), "{width}");
        // Cost fits a phone's portrait tree, context a little wider.
        let inner = drawn.inner.width;
        if inner >= 34 {
            assert_eq!(drawn.cost_end_x.len(), 21, "{width}");
        }
        if inner >= 40 {
            assert_eq!(drawn.percent_x.len(), 21, "{width}");
        }
    }
}

#[test]
fn long_and_unicode_names_truncate_with_an_ellipsis_and_show_in_full_when_selected() {
    for (width, selected, name) in [
        (
            36,
            "w0",
            "refactor-the-authentication-middleware-and-session-store",
        ),
        (60, "w1", "日本語のとても長いエージェントの名前"),
        (
            92,
            "w3",
            "emoji-🚀-rocket-launch-coordinator-with-a-long-tail",
        ),
    ] {
        let mut app = app(crowded(), selected);
        let drawn = drawn(&mut app, width, 60);
        let truncated: Vec<_> = drawn.rows.iter().filter(|r| r.contains('…')).collect();
        assert!(!truncated.is_empty(), "{width}: {:#?}", drawn.rows);
        assert!(
            drawn.rows.iter().all(|row| !row.contains(name)),
            "{width}: {name} should be truncated: {:#?}",
            drawn.rows
        );
        // The bottom border holds the selected agent's whole name (or as
        // much as the border fits).
        let bottom: String = drawn.bottom.chars().filter(|c| *c != '─').collect();
        let shown: String = name
            .chars()
            .take(bottom.chars().count().saturating_sub(4))
            .collect();
        assert!(
            drawn.bottom.contains(name) || bottom.contains(&shown[..shown.len().min(12)]),
            "{width}: bottom border {:?} lacks {name}",
            drawn.bottom
        );
        if Span::raw(name).width() + 2 <= drawn.inner.width as usize {
            assert!(drawn.bottom.contains(name), "{width}: {:?}", drawn.bottom);
        }
    }
    // A short selected name is whole in its row: no bottom-border title.
    let mut app = app(crowded(), "w2");
    let drawn = drawn(&mut app, 60, 60);
    assert!(
        drawn.bottom.contains("──────────────"),
        "{:?}",
        drawn.bottom
    );
    assert!(!drawn.bottom.contains("w3"), "{:?}", drawn.bottom);
}

#[test]
fn short_names_are_never_truncated() {
    for width in WIDTHS {
        let mut app = app(crowded(), "w2");
        let drawn = drawn(&mut app, width, 60);
        let mut names = vec!["Demi", "w3"];
        // Short names need only a little room beyond the floor.
        if drawn.inner.width >= 48 {
            names.extend(["backend-impl", "backend-tests"]);
        }
        for name in names {
            assert!(
                drawn.rows.iter().any(|r| r.contains(&format!(" {name} "))),
                "{width}: {name} must stay whole: {:#?}",
                drawn.rows
            );
        }
    }
}

#[test]
fn deep_nesting_is_capped_so_names_and_status_stay_visible() {
    for width in WIDTHS {
        let mut app = app(crowded(), "deep7");
        let drawn = drawn(&mut app, width, 60);
        let inner = drawn.inner;
        // Indentation never takes more than a fifth of the row (12 at most).
        for row in &drawn.rows {
            let indent = row.chars().take_while(|c| *c == ' ').count();
            assert!(
                indent <= (inner.width as usize / 5).clamp(2, 12),
                "{width}: indent {indent}: {row:?}"
            );
        }
        // Every nested row keeps a recognisable piece of its name.
        let nested = drawn.rows.iter().filter(|r| r.contains("nes")).count();
        assert_eq!(nested, 8, "{width}: {:#?}", drawn.rows);
    }
}

#[test]
fn tiny_terminals_draw_without_panicking() {
    for width in 1..=30 {
        for height in [3, 6, 12] {
            let mut app = app(crowded(), "deep7");
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
        }
    }
}

#[test]
fn failed_and_interrupted_rows_keep_an_attention_glyph_when_activity_is_dropped() {
    let mut agents = crowded();
    // Turn status resets to idle when an agent fails or is interrupted.
    agents[1].lifecycle =
        serde_json::from_value(json!({"state":"failed","message":"boom"})).unwrap();
    agents[4].lifecycle =
        serde_json::from_value(json!({"state":"interrupted","reason":"daemon restart"})).unwrap();
    agents[1].status = demi_protocol::agent::RunStatus::Idle;
    agents[4].status = demi_protocol::agent::RunStatus::Idle;
    let names = [agents[1].name.clone(), agents[4].name.clone()];
    for width in [28u16, 92] {
        let mut app = app(agents.clone(), "w0");
        let drawn = drawn(&mut app, width, 60);
        for name in &names {
            let row = drawn
                .rows
                .iter()
                .find(|r| r.contains(&name[..4]))
                .unwrap_or_else(|| panic!("{width}: {name}: {:#?}", drawn.rows));
            assert!(row.contains(" ! "), "{width}: {row:?}");
        }
        assert!(all_equal(&drawn.glyph_x), "{width}: {:#?}", drawn.rows);
    }
}

#[test]
fn selecting_a_row_running_a_long_tool_never_moves_the_columns() {
    let tool_view = || {
        demi_render::TranscriptView::new(vec![demi_render::model::Item {
            id: 0,
            rev: 0,
            body: demi_render::model::ItemBody::Tool(demi_render::model::Tool {
                name: "functions.web_search_with_a_long_name".into(),
                kind: demi_render::model::ToolKind::Other,
                params: String::new(),
                status: demi_render::model::ToolStatus::Running,
                output: vec![],
                summary: None,
            }),
        }])
    };
    for width in [36u16, 60, 126] {
        let mut idle = app(crowded(), "w1");
        let before = drawn(&mut idle, width, 60);
        // w2 runs a tool (every third worker does).
        let mut busy = app(crowded(), "w2");
        busy.transcript.view = tool_view();
        let after = drawn(&mut busy, width, 60);
        assert_eq!(before.glyph_x, after.glyph_x, "{width}");
        assert_eq!(before.percent_x, after.percent_x, "{width}");
        assert_eq!(before.cost_end_x, after.cost_end_x, "{width}");
        assert!(
            after.rows.iter().any(|r| r.contains("⚙ func")),
            "{width}: the tool shows in its slot: {:#?}",
            after.rows
        );
    }
}

#[test]
fn a_tap_on_the_tree_border_never_selects_an_undrawn_row() {
    use crossterm::event::{MouseButton, MouseEventKind};
    for width in [36u16, 126] {
        // A short pane: rows continue below the bottom border.
        let mut app = app(crowded(), "w0");
        let (_, tree) = draw(&mut app, width, 14);
        for y in [tree.y, tree.bottom() - 1] {
            app.mouse(MouseEventKind::Down(MouseButton::Left), tree.x + 3, y);
            app.mouse(MouseEventKind::Up(MouseButton::Left), tree.x + 3, y);
            app.finish_sidebar_click();
            assert_eq!(app.selected, Some("w0".into()), "{width}: border row {y}");
            app.focus = Focus::Tree;
        }
        // A real row still selects.
        app.mouse(
            MouseEventKind::Down(MouseButton::Left),
            tree.x + 3,
            tree.y + 1,
        );
        app.mouse(
            MouseEventKind::Up(MouseButton::Left),
            tree.x + 3,
            tree.y + 1,
        );
        app.finish_sidebar_click();
        assert_eq!(app.selected, Some("d".into()), "{width}");
    }
}

#[test]
fn dragging_the_side_tree_border_resizes_it_within_limits_for_the_session() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let left = MouseButton::Left;
    let mut app = app(crowded(), "w0");
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 50, "default: a third of the screen");
    let border = tree.right() - 1;

    // Wider than the default maximum, with names getting the room.
    app.mouse(MouseEventKind::Down(left), border, tree.y + 5);
    assert_eq!(app.selected, Some("w0".into()), "grabbing selects nothing");
    app.mouse(MouseEventKind::Drag(left), 79, tree.y + 5);
    app.mouse(MouseEventKind::Up(left), 79, tree.y + 5);
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 80);

    // Clamped: the agent pane keeps 40 columns, the tree keeps 25.
    let border = tree.right() - 1;
    app.mouse(MouseEventKind::Down(left), border, tree.y + 1);
    app.mouse(MouseEventKind::Drag(left), 149, tree.y + 1);
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 110);
    // 21 columns still clamps to 25 without triggering the snap at 20.
    app.mouse(MouseEventKind::Drag(left), 20, tree.y + 1);
    app.mouse(MouseEventKind::Up(left), 20, tree.y + 1);
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 25);

    // A drag that didn't start on the border changes nothing.
    app.mouse(MouseEventKind::Down(left), tree.x + 3, tree.y + 1);
    app.mouse(MouseEventKind::Drag(left), 100, tree.y + 1);
    app.mouse(MouseEventKind::Up(left), 100, tree.y + 1);
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 25);

    // The release point counts, with no motion report before it.
    let border = tree.right() - 1;
    app.mouse(MouseEventKind::Down(left), border, tree.y + 1);
    app.mouse(MouseEventKind::Up(left), 59, tree.y + 1);
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 60);

    // The narrow layout ignores the dragged width and ends a held drag;
    // the width applies again when wide.
    let border = tree.right() - 1;
    app.mouse(MouseEventKind::Down(left), border, tree.y + 1);
    draw(&mut app, 80, 30);
    app.mouse(MouseEventKind::Drag(left), 30, tree.y + 1);
    app.mouse(MouseEventKind::Up(left), 30, tree.y + 1);
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 60);

    // A modal ends the gesture: motion after it never resizes.
    let border = tree.right() - 1;
    app.mouse(MouseEventKind::Down(left), border, tree.y + 1);
    app.help = true;
    app.mouse(MouseEventKind::Drag(left), 90, tree.y + 1);
    app.help = false;
    app.mouse(MouseEventKind::Drag(left), 90, tree.y + 1);
    app.mouse(MouseEventKind::Up(left), 90, tree.y + 1);
    let (_, tree) = draw(&mut app, 150, 30);
    assert_eq!(tree.width, 60);
}
