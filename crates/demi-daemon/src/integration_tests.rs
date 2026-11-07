//! Final-feature contracts, against disposable registries and a mock notifier.
use super::history_tests::{daemon, record};
use super::*;
use demi_adapters::driver::Settlement;
use demi_protocol::agent::AutoPark;
use demi_protocol::attach::LeaseState;
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::AgentEvent;
use demi_protocol::interaction::InteractionRequest;
use serde_json::json;

fn question(worker: &AgentId) -> InteractionRequest {
    serde_json::from_value(json!({
        "id":"question", "agentId":worker, "createdAt":1, "nativeId":"ui-1",
        "body":{"kind":"elicitation", "request":{
            "mode":"form", "sessionId":"test", "message":"Which?",
            "requestedSchema":{"type":"object", "properties":{}}
        }}
    }))
    .unwrap()
}

#[test]
fn configured_director_name_changes_only_persisted_name_and_spec() {
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
    let mut director = record("D1".into());
    director.name = "director".into();
    director.role = Role::Director;
    director.depth = 0;
    director.spec.role = Role::Director;
    director.spec.name = Some(director.name.clone());
    d.reg.insert_agent(&director).unwrap();
    let mut child = record("W1".into());
    child.parent_id = Some(director.id.clone());
    child.spec.parent_id = child.parent_id.clone();
    d.reg.insert_agent(&child).unwrap();
    d.reg.open_request(&question(&child.id), 1).unwrap();

    d.reg.configure_director_name(Some("Demi")).unwrap();
    let updated = d.reg.agent(&director.id).unwrap().unwrap();
    assert_eq!(updated.name, "Demi");
    assert_eq!(updated.spec.name.as_deref(), Some("Demi"));
    assert_eq!(updated.session_ref, director.session_ref);
    assert_eq!(updated.lifecycle, director.lifecycle);
    assert_eq!(updated.role, Role::Director);
    assert_eq!(updated.depth, 0);
    assert_eq!(updated.created_at, director.created_at);
    assert_eq!(
        d.reg.agent(&child.id).unwrap().unwrap().parent_id,
        Some(director.id.clone())
    );
    assert_eq!(d.reg.pending_request_routes().unwrap()[0].0, director.id);
    // Unsetting the optional setting never rewrites an existing identity.
    d.reg.configure_director_name(None).unwrap();
    assert_eq!(d.reg.agent(&director.id).unwrap().unwrap().name, "Demi");
    d.reg.configure_director_name(Some("director")).unwrap();
    assert_eq!(d.reg.agent(&director.id).unwrap().unwrap().name, "director");
}

#[test]
fn configured_director_name_refuses_collisions_and_ambiguous_directors_without_changes() {
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
    let mut director = record("director".into());
    director.role = Role::Director;
    director.spec.role = Role::Director;
    director.depth = 0;
    d.reg.insert_agent(&director).unwrap();
    let worker = record("Demi".into());
    d.reg.insert_agent(&worker).unwrap();
    let error = d.reg.configure_director_name(Some("Demi")).unwrap_err();
    assert!(error.contains("already used by agent Demi"), "{error}");
    assert_eq!(d.reg.agent(&director.id).unwrap().unwrap().name, "director");
    assert_eq!(d.reg.agent(&worker.id).unwrap().unwrap().role, Role::Worker);
    d.reg.configure_director_name(Some("demi")).unwrap();
    assert_eq!(
        d.reg.agent(&director.id).unwrap().unwrap().name,
        "demi",
        "names remain case sensitive"
    );
    let mut other = record("other".into());
    other.role = Role::Director;
    d.reg.insert_agent(&other).unwrap();
    let error = d.reg.configure_director_name(Some("third")).unwrap_err();
    assert!(error.contains("multiple global directors"), "{error}");
    assert_eq!(d.reg.agent(&director.id).unwrap().unwrap().name, "demi");
    assert_eq!(d.reg.agent(&other.id).unwrap().unwrap().name, "other");
}

#[tokio::test]
async fn replacement_name_collision_is_checked_before_stopping_the_current_director() {
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
    let mut director = record("Demi".into());
    director.role = Role::Director;
    director.spec.role = Role::Director;
    director.depth = 0;
    d.reg.insert_agent(&director).unwrap();
    d.reg.insert_agent(&record("director".into())).unwrap();
    let error = d.new_director().await.unwrap_err();
    assert!(error.contains("already used by agent director"), "{error}");
    assert_eq!(
        d.reg.agent(&director.id).unwrap().unwrap().lifecycle,
        director.lifecycle
    );
    assert_eq!(
        d.reg.agent(&director.id).unwrap().unwrap().role,
        Role::Director
    );
}

#[test]
fn actual_pending_results_and_request_routes_block_idle_park_and_follow_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
    let mut old = record("old".into());
    old.role = Role::Director;
    old.spec.role = Role::Director;
    old.depth = 0;
    d.reg.insert_agent(&old).unwrap();
    let mut worker = record("worker".into());
    worker.parent_id = Some(old.id.clone());
    worker.spec.parent_id = worker.parent_id.clone();
    d.reg.insert_agent(&worker).unwrap();
    let guard = &d.cfg.pending_delivery_guard;
    assert!(!guard.has_pending(&d.reg, &old.id).unwrap());
    d.reg
        .settle(
            &worker,
            1,
            1,
            now(),
            Settlement {
                status: TurnStatus::Done,
                text: "result".into(),
                error: None,
                usage: None,
            },
        )
        .unwrap();
    assert!(guard.has_pending(&d.reg, &old.id).unwrap());
    assert!(!guard.has_pending(&d.reg, &worker.id).unwrap());
    let deliveries = d.reg.pending_deliveries().unwrap();
    d.reg
        .delivery_state(&[deliveries[0].id.clone()], "claimed")
        .unwrap();
    assert!(!guard.has_pending(&d.reg, &old.id).unwrap());

    let request = question(&worker.id);
    d.reg.open_request(&request, 1).unwrap();
    assert!(
        guard.has_pending(&d.reg, &old.id).unwrap(),
        "real request route blocks even with no result pending"
    );
    // Add another pending result so both kinds of outstanding work move.
    d.reg
        .settle(
            &worker,
            1,
            2,
            now(),
            Settlement {
                status: TurnStatus::Done,
                text: "next result".into(),
                error: None,
                usage: None,
            },
        )
        .unwrap();
    let mut next = record("new".into());
    next.role = Role::Director;
    next.spec.role = Role::Director;
    next.depth = 0;
    assert_eq!(
        d.reg.replace_director(&old.id, &next, None, None).unwrap(),
        [worker.id.clone()]
    );
    assert!(!guard.has_pending(&d.reg, &old.id).unwrap());
    assert!(guard.has_pending(&d.reg, &next.id).unwrap());
    assert_eq!(
        d.reg.pending_deliveries().unwrap()[0].parent_id.as_ref(),
        Some(&next.id)
    );
    assert_eq!(d.reg.pending_request_routes().unwrap()[0].0, next.id);
    let pending = d.reg.pending_deliveries().unwrap();
    d.reg
        .delivery_state(&[pending[0].id.clone()], "delivered")
        .unwrap();
    assert!(guard.has_pending(&d.reg, &next.id).unwrap());
    d.reg.mark_request_routes_delivered(&[request.id]).unwrap();
    assert!(!guard.has_pending(&d.reg, &next.id).unwrap());
    assert_eq!(
        d.reg.open_requests(None).unwrap().len(),
        1,
        "route completion must not close owner's inbox"
    );
}

#[test]
fn notification_listener_matches_router_for_stopped_dead_parked_and_attached_parents() {
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
    let mut parent = record("parent".into());
    parent.role = Role::Director;
    d.reg.insert_agent(&parent).unwrap();
    assert!(crate::delivery::listening_parent(&d, &parent.id).unwrap());
    for lifecycle in [
        Lifecycle::Queued,
        Lifecycle::Starting,
        Lifecycle::Attached,
        Lifecycle::Interrupted {
            reason: Some("lost".into()),
        },
        Lifecycle::Stopped(StopReason::RateLimited { resets_at: None }),
        Lifecycle::Running, // A label without an actual shim is not a listener.
    ] {
        d.reg.set_lifecycle(&parent.id, &lifecycle).unwrap();
        assert!(
            !crate::delivery::listening_parent(&d, &parent.id).unwrap(),
            "{lifecycle:?}"
        );
    }
    d.reg
        .set_lifecycle(
            &parent.id,
            &Lifecycle::Parked {
                auto: Some(AutoPark {
                    idle_minutes: 1,
                    at: now(),
                }),
            },
        )
        .unwrap();
    assert!(crate::delivery::listening_parent(&d, &parent.id).unwrap());
    d.reg
        .set_stop_intent(&parent.id, Some(StopMode::Park))
        .unwrap();
    assert!(!crate::delivery::listening_parent(&d, &parent.id).unwrap());
    d.reg.set_stop_intent(&parent.id, None).unwrap();

    let mut lease = crate::attach::Lease::new(&d.cfg, &parent, false);
    d.reg.save_lease(&parent.id, &lease).unwrap();
    let (bridge, receiver) = crate::delivery::bridge(d.clone(), parent.id.clone());
    assert!(
        !crate::delivery::listening_parent(&d, &parent.id).unwrap(),
        "releasing lease cannot accept attached pushes"
    );
    lease.status.state = LeaseState::Attached;
    d.reg.save_lease(&parent.id, &lease).unwrap();
    assert!(crate::delivery::listening_parent(&d, &parent.id).unwrap());
    lease.status.state = LeaseState::Resuming;
    d.reg.save_lease(&parent.id, &lease).unwrap();
    assert!(!crate::delivery::listening_parent(&d, &parent.id).unwrap());
    lease.status.state = LeaseState::Attached;
    d.reg.save_lease(&parent.id, &lease).unwrap();
    drop(receiver);
    assert!(
        !crate::delivery::listening_parent(&d, &parent.id).unwrap(),
        "closed bridge receiver is not a listener"
    );
    drop(bridge);
}

#[test]
fn normalized_settlement_and_request_events_notify_with_mock_and_focus_suppression() {
    use crate::notifications::{DesktopNotifier, NotificationService};
    use demi_protocol::daemon::{DesktopEnvironment, NotificationSettings, TuiPresenceParams};
    struct Capture(std::sync::mpsc::Sender<String>);
    impl DesktopNotifier for Capture {
        fn show(&self, _: &DesktopEnvironment, summary: &str, _: &str) -> Result<()> {
            self.0.send(summary.into()).map_err(|e| e.to_string())
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
    let parent = record("director".into());
    d.reg.insert_agent(&parent).unwrap();
    let mut child = record("child".into());
    child.parent_id = Some(parent.id.clone());
    d.reg.insert_agent(&child).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let service =
        NotificationService::with_notifier(NotificationSettings::default(), Arc::new(Capture(tx)));
    service.capture_first_tui_environment(DesktopEnvironment::default());
    let settled = AgentEvent::Status {
        status: RunStatus::Idle,
        detail: None,
    };
    service.observe(&d, &child.id, RunStatus::Thinking, &settled);
    assert!(
        rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "eligible parked parent suppresses completion"
    );
    d.reg
        .set_lifecycle(&parent.id, &Lifecycle::Stopped(StopReason::User))
        .unwrap();
    service.observe(&d, &child.id, RunStatus::Thinking, &settled);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "Agent finished"
    );

    let questioner = record("questioner".into());
    d.reg.insert_agent(&questioner).unwrap();
    let tui = service.register_tui();
    tui.update(TuiPresenceParams {
        visible: true,
        focused_agent_id: Some(questioner.id.clone()),
    });
    let opened = AgentEvent::InteractionOpen(question(&questioner.id));
    service.observe(&d, &questioner.id, RunStatus::Tool, &opened);
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    tui.update(TuiPresenceParams {
        visible: false,
        focused_agent_id: Some(questioner.id.clone()),
    });
    service.observe(&d, &questioner.id, RunStatus::Tool, &opened);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "Agent needs input"
    );
}
