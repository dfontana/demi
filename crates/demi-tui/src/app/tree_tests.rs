use super::{App, Role, natural_cmp};
use crate::app::test_support::row;
use std::cmp::Ordering;

#[test]
fn natural_order_compares_numeric_runs_and_keeps_zero_equivalents_tied() {
    assert_eq!(natural_cmp("w9", "w10"), Ordering::Less);
    assert_eq!(natural_cmp("a02b", "a2c"), Ordering::Less);
    assert_eq!(natural_cmp("agent-0002", "agent-2"), Ordering::Equal);
    assert_eq!(natural_cmp("worker", "worker-0"), Ordering::Less);
}

#[test]
fn chooser_sorts_siblings_stably_and_recovers_orphans_and_cycles() {
    let agent = |id, name: &str, parent: Option<&str>, role| {
        let mut row = row(id);
        row.name = name.into();
        row.parent_id = parent.map(Into::into);
        row.role = role;
        row
    };
    let (d, w) = (Role::Director, Role::Worker);
    let app = App {
        agents: vec![
            agent("late", "w10", Some("r2"), w),
            agent("cycle-b", "b", Some("cycle-a"), d),
            agent("r10", "dir10", None, d),
            agent("deep", "leaf", Some("early"), w),
            agent("early", "w02", Some("r2"), w),
            agent("orphan-leaf", "leaf", Some("orphan"), w),
            agent("tie", "w2", Some("r2"), w),
            agent("orphan", "dir3", Some("missing"), d),
            agent("cycle-a", "a", Some("cycle-b"), w),
            agent("r2", "dir2", None, d),
        ],
        ..App::default()
    };
    let chat_rows = app.chat_rows();
    assert_eq!(
        chat_rows
            .iter()
            .map(|chat| (
                chat.row.id.0.as_str(),
                chat.level,
                chat.root.map(|id| id.0.as_str())
            ))
            .collect::<Vec<_>>(),
        [
            ("r2", 0, Some("r2")),
            ("early", 1, Some("r2")),
            ("deep", 2, Some("r2")),
            ("tie", 1, Some("r2")),
            ("late", 1, Some("r2")),
            ("orphan", 0, None),
            ("orphan-leaf", 1, None),
            ("r10", 0, Some("r10")),
            ("cycle-b", 0, None),
            ("cycle-a", 1, None),
        ]
    );
    for chat in chat_rows {
        assert_eq!(app.director_root_for(&chat.row.id).as_ref(), chat.root);
    }
}
