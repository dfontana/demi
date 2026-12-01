use demi_protocol::panel::*;
use serde_json::json;

fn view() -> PanelReply {
    serde_json::from_value(json!({"kind":"view","view":{"instance":"a","rev":1,"title":"Fixture","rows":[{"id":"1","label":"示例","actions":[],"details":[{"label":"Detail","value":"Visible"}]}],"actions":[{"actionRef":"remove","label":"Remove"}]}})).unwrap()
}

#[test]
fn strict_bounded_inert_projections() {
    let PanelReply::View { mut view } = view() else {
        unreachable!()
    };
    assert!(view.valid());
    assert!(view.offers("remove"));
    view.rows[0].actions = view.actions.clone();
    assert!(!view.valid(), "duplicate ref at distinct UI levels");
    view.rows[0].actions.clear();
    view.rows[0].details[0].value = "\u{2068}spoof".into();
    assert!(!view.valid());
    view.rows[0].details[0].value = "x".repeat(MAX_DETAIL);
    view.rows = (0..MAX_ROWS)
        .map(|i| PanelRow {
            id: i.to_string(),
            ..view.rows[0].clone()
        })
        .collect();
    assert!(
        !PanelReply::View { view }.valid(),
        "total budget even when individual fields fit"
    );
    assert!(
        serde_json::from_value::<PanelOp>(
            json!({"kind":"apply","instance":"i","plan":"p","args":{"command":"unexpected"}})
        )
        .is_err()
    );
}

#[test]
fn review_has_only_bounded_change_and_location() {
    let mut review = PanelReview {
        change: "Enable item".into(),
        location: "Current session".into(),
    };
    assert!(review.valid());
    review.location = " ".into();
    assert!(!review.valid());
    review.location = "x".repeat(MAX_DETAIL + 1);
    assert!(!review.valid());
    assert!(
        serde_json::from_value::<PanelReview>(json!({"change":"x","location":"y","command":"z"}))
            .is_err()
    );
    assert!(!valid_id("../a"));
}

#[test]
fn direct_marker_is_optional_unique_and_row_local() {
    let PanelReply::View { mut view } = view() else {
        unreachable!()
    };
    let mut toggle = view.actions.remove(0);
    assert!(!toggle.direct);
    toggle.direct = true;
    view.rows[0].actions.push(toggle.clone());
    assert!(view.valid());
    toggle.action_ref = "second".into();
    view.actions.push(toggle.clone());
    assert!(!view.valid());
    view.actions.clear();
    view.rows[0].actions.push(toggle);
    assert!(!view.valid());
}

#[test]
fn panel_shortcuts_are_unique_across_the_panel_and_each_row() {
    let PanelReply::View { mut view } = view() else {
        unreachable!()
    };
    let mut action = view.actions.remove(0);
    action.key = Some("R".into());
    view.actions.push(action.clone());
    assert!(
        view.valid(),
        "a panel-wide shortcut works without a selected row"
    );
    action.action_ref = "other".into();
    view.actions.push(action.clone());
    assert!(!view.valid(), "panel-wide duplicate");
    view.actions.pop();
    view.rows[0].actions.push(action.clone());
    assert!(!view.valid(), "panel and row cannot shadow each other");
    view.rows[0].actions.clear();
    view.actions[0].key = Some("C".into());
    view.rows[0].actions.push(action.clone());
    action.action_ref = "second".into();
    view.rows[0].actions.push(action);
    assert!(!view.valid(), "no ambiguous R");
    view.rows[0].actions[1].key = Some("Z".into());
    assert!(view.valid());
    let mut another = view.rows[0].clone();
    another.id = "another".into();
    for a in &mut another.actions {
        a.action_ref.push_str("-other");
    }
    view.rows.push(another);
    assert!(view.valid(), "different rows can reuse shortcuts");
    view.rows[0].actions[1].key = Some("esc".into());
    assert!(!view.valid());
}
