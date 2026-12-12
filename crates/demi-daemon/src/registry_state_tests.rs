//! Stable schema-1 text values and the existing conditional transitions.
use super::*;
use crate::daemon::test_support::{director_record, question, record, settle, temp_registry};
use demi_protocol::delivery::TurnStatus;

fn request_state(reg: &Registry, req: &InteractionRequest) -> RequestState {
    let (stored, state) = reg.request(&req.id).unwrap().unwrap();
    assert_eq!(stored, *req);
    state
}

fn roundtrip<S: FromSql + ToSql + std::fmt::Display + std::fmt::Debug + PartialEq>(
    c: &Connection,
    state: S,
    text: &str,
) {
    assert_eq!(state.to_string(), text);
    let (stored, kind): (String, String) = c
        .query_row("SELECT ?1, typeof(?1)", [&state], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((stored.as_str(), kind.as_str()), (text, "text"));
    let decoded: S = c.query_row("SELECT ?1", [text], |r| r.get(0)).unwrap();
    assert_eq!(decoded, state, "legacy unquoted SQL text, not JSON");
}

#[test]
fn state_sql_roundtrips_keep_every_legacy_text_value() {
    let c = Connection::open_in_memory().unwrap();
    for (state, text) in [
        (RequestState::Open, "open"),
        (RequestState::Answering, "answering"),
        (RequestState::Answered, "answered"),
        (RequestState::Cancelled, "cancelled"),
        (RequestState::Expired, "expired"),
    ] {
        assert_eq!(state.as_str(), text);
        roundtrip(&c, state, text);
    }
    for (state, text) in [
        (RouteState::Pending, "pending"),
        (RouteState::Delivered, "delivered"),
    ] {
        assert_eq!(state.as_str(), text);
        roundtrip(&c, state, text);
    }
    for (state, text) in [
        (DeliveryState::Pending, "pending"),
        (DeliveryState::Delivered, "delivered"),
        (DeliveryState::Claimed, "claimed"),
    ] {
        assert_eq!(state.as_str(), text);
        roundtrip(&c, state, text);
    }
    for (outcome, state, wire) in [
        (
            CloseOutcome::Answered,
            RequestState::Answered,
            "\"answered\"",
        ),
        (
            CloseOutcome::Cancelled,
            RequestState::Cancelled,
            "\"cancelled\"",
        ),
        (CloseOutcome::Expired, RequestState::Expired, "\"expired\""),
    ] {
        assert_eq!(RequestState::from(outcome), state);
        assert_eq!(to_json(&outcome), wire, "protocol enum is unchanged");
    }
}

fn rejects_invalid<S: FromSql + std::fmt::Debug>(table: &str, valid: &str) {
    let c = Connection::open_in_memory().unwrap();
    for invalid in [
        "".into(),
        valid.to_uppercase(),
        format!("\"{valid}\""),
        "typo".into(),
    ] {
        let error = c
            .query_row("SELECT ?1", [&invalid], |r| r.get::<_, S>(0))
            .unwrap_err()
            .to_string();
        assert!(error.contains(table), "{error}");
        assert!(error.contains(&format!("{invalid:?}")), "{error}");
        assert!(error.contains("expected"), "{error}");
    }
    for value in ["NULL", "42", "X'ff'"] {
        assert!(
            c.query_row(&format!("SELECT {value}"), [], |r| r.get::<_, S>(0))
                .is_err()
        );
    }
}

#[test]
fn state_decoders_reject_unknown_json_cased_and_nontext_values() {
    rejects_invalid::<RequestState>("requests.state", "open");
    rejects_invalid::<RouteState>("request_routes.state", "pending");
    rejects_invalid::<DeliveryState>("result_routes.state", "pending");
    // Other enums' valid values are not accepted accidentally.
    assert!(RequestState::column_result(ValueRef::Text(b"pending")).is_err());
    assert!(RouteState::column_result(ValueRef::Text(b"claimed")).is_err());
    assert!(DeliveryState::column_result(ValueRef::Text(b"open")).is_err());
}

#[test]
fn invalid_request_lookup_names_id_and_column_without_repairing_filtered_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demi.db");
    let mut reg = Registry::open(&path).unwrap();
    let worker = record("worker".into());
    reg.insert_agent(&worker).unwrap();
    let req = question("bad-state", &worker.id, 1);
    reg.open_request(&req, 1).unwrap();
    for invalid in ["", "Open", "\"open\"", "typo"] {
        reg.with(|c| {
            c.execute("UPDATE requests SET state = ?1", [invalid])
                .map(drop)
        })
        .unwrap();
        drop(reg);
        reg = Registry::open(&path).unwrap();
        let error = reg.request(&req.id).unwrap_err();
        assert!(
            error.contains("request bad-state requests.state"),
            "{error}"
        );
        assert!(error.contains(&format!("{invalid:?}")), "{error}");
        assert!(reg.open_requests(None).unwrap().is_empty());
        assert_eq!(reg.row(&worker).unwrap().open_requests, 0);
        assert!(!reg.claim_request_answer(&req.id).unwrap());
        reg.finish_request_answer(&req.id, true).unwrap();
        reg.close_request(&req.id, CloseOutcome::Cancelled).unwrap();
        reg.expire_requests(&worker.id).unwrap();
        assert_eq!(
            reg.request(&req.id).unwrap_err(),
            error,
            "no repair/migration or fallback"
        );
    }
    for value in ["X'ff'", "42"] {
        reg.with(|c| {
            c.execute(&format!("UPDATE requests SET state = {value}"), [])
                .map(drop)
        })
        .unwrap();
        let error = reg.request(&req.id).unwrap_err();
        assert!(
            error.contains("request bad-state requests.state"),
            "{error}"
        );
    }
    assert!(
        reg.with(|c| c.execute("UPDATE requests SET state = NULL", []).map(drop))
            .is_err()
    );
}

#[test]
fn request_claim_refusal_acceptance_and_late_close_keep_first_answer() {
    let (_dir, reg) = temp_registry();
    let worker = record("worker".into());
    reg.insert_agent(&worker).unwrap();
    let req = question("answer", &worker.id, 1);
    reg.open_request(&req, 1).unwrap();
    assert_eq!(request_state(&reg, &req), RequestState::Open);
    assert!(reg.claim_request_answer(&req.id).unwrap());
    assert!(!reg.claim_request_answer(&req.id).unwrap());
    assert_eq!(request_state(&reg, &req), RequestState::Answering);
    assert!(reg.open_requests(None).unwrap().is_empty());
    assert_eq!(reg.row(&worker).unwrap().open_requests, 0);
    reg.open_request(&req, 1).unwrap();
    assert_eq!(
        request_state(&reg, &req),
        RequestState::Answering,
        "replay cannot undo a claim"
    );
    reg.finish_request_answer(&req.id, false).unwrap();
    assert_eq!(request_state(&reg, &req), RequestState::Open);
    assert!(reg.claim_request_answer(&req.id).unwrap());
    reg.finish_request_answer(&req.id, true).unwrap();
    for outcome in [
        CloseOutcome::Answered,
        CloseOutcome::Cancelled,
        CloseOutcome::Expired,
    ] {
        reg.close_request(&req.id, outcome).unwrap();
        reg.finish_request_answer(&req.id, false).unwrap();
        reg.expire_requests(&worker.id).unwrap();
        reg.open_request(&req, 1).unwrap();
        assert_eq!(request_state(&reg, &req), RequestState::Answered);
        assert!(!reg.claim_request_answer(&req.id).unwrap());
    }
    assert!(reg.open_requests(None).unwrap().is_empty());
    assert!(reg.request(&RequestId("unknown".into())).unwrap().is_none());
    assert!(
        !reg.claim_request_answer(&RequestId("unknown".into()))
            .unwrap()
    );
}

#[test]
fn close_and_expire_cover_open_and_answering_only_and_keep_inbox_order_and_scope() {
    let (_dir, reg) = temp_registry();
    let worker = record("worker".into());
    let other = record("other".into());
    reg.insert_agent(&worker).unwrap();
    reg.insert_agent(&other).unwrap();
    for claimed in [false, true] {
        for outcome in [
            CloseOutcome::Answered,
            CloseOutcome::Cancelled,
            CloseOutcome::Expired,
        ] {
            let req = question(&format!("{claimed}-{outcome:?}"), &worker.id, 1);
            reg.open_request(&req, 1).unwrap();
            if claimed {
                assert!(reg.claim_request_answer(&req.id).unwrap());
            }
            reg.close_request(&req.id, outcome).unwrap();
            reg.finish_request_answer(&req.id, true).unwrap();
            reg.finish_request_answer(&req.id, false).unwrap();
            reg.expire_requests(&worker.id).unwrap();
            assert_eq!(request_state(&reg, &req), RequestState::from(outcome));
        }
    }
    let a = question("a", &worker.id, 2);
    let b = question("b", &worker.id, 2);
    let earlier = question("earlier", &other.id, 1);
    for req in [&b, &a, &earlier] {
        reg.open_request(req, 1).unwrap();
    }
    assert_eq!(
        reg.open_requests(None).unwrap(),
        [earlier.clone(), a.clone(), b.clone()]
    );
    assert_eq!(
        reg.open_requests(Some(&worker.id)).unwrap(),
        [a.clone(), b.clone()]
    );
    assert!(reg.claim_request_answer(&b.id).unwrap());
    reg.expire_requests(&worker.id).unwrap();
    assert_eq!(request_state(&reg, &a), RequestState::Expired);
    assert_eq!(request_state(&reg, &b), RequestState::Expired);
    assert_eq!(reg.open_requests(None).unwrap(), [earlier]);
}

#[test]
fn route_delivery_replay_replacement_and_removal_keep_existing_filters() {
    let (_dir, reg) = temp_registry();
    let parent = director_record("parent".into());
    reg.insert_agent(&parent).unwrap();
    let mut worker = record("worker".into());
    worker.parent_id = Some(parent.id.clone());
    worker.spec.parent_id = worker.parent_id.clone();
    reg.insert_agent(&worker).unwrap();
    let human = record("human-child".into());
    reg.insert_agent(&human).unwrap();
    let open = question("open", &worker.id, 2);
    let closed = question("closed", &worker.id, 1);
    let human_req = question("human", &human.id, 1);
    for req in [&open, &closed, &human_req] {
        reg.open_request(req, 1).unwrap();
    }
    let routes = reg.pending_request_routes().unwrap();
    assert_eq!(
        routes
            .iter()
            .map(|(_, r)| &r.request.id)
            .collect::<Vec<_>>(),
        [&closed.id, &open.id]
    );
    assert!(routes.iter().all(|(id, _)| id == &parent.id));
    reg.mark_request_routes_delivered(&[open.id.clone(), closed.id.clone()])
        .unwrap();
    reg.open_request(&open, 1).unwrap();
    assert!(
        reg.pending_request_routes().unwrap().is_empty(),
        "open replay does not re-pend a delivered route"
    );
    reg.close_request(&closed.id, CloseOutcome::Cancelled)
        .unwrap();
    let mut next = parent.clone();
    next.id = "next".into();
    next.name = "next".into();
    reg.replace_director(&parent.id, &next, None, None).unwrap();
    assert_eq!(
        reg.pending_request_routes().unwrap(),
        [(
            next.id.clone(),
            RoutedRequest {
                request: open.clone(),
                agent_name: worker.name.clone()
            }
        )]
    );
    assert_eq!(reg.open_requests(None).unwrap(), [human_req, open.clone()]);
    reg.mark_request_routes_delivered(&[open.id]).unwrap();
    assert!(reg.pending_request_routes().unwrap().is_empty());
    reg.remove_agent(&worker.id).unwrap();
    assert_eq!(
        reg.with(
            |c| c.query_row("SELECT COUNT(*) FROM request_routes", [], |r| r
                .get::<_, u32>(0))
        )
        .unwrap(),
        1,
        "only human child's route remains"
    );
}

#[test]
fn delivery_pending_claimed_and_delivered_are_first_commit_wins_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demi.db");
    let reg = Registry::open(&path).unwrap();
    let worker = record("worker".into());
    reg.insert_agent(&worker).unwrap();
    settle(&reg, &worker, 1, TurnStatus::Done, "result 1");
    settle(&reg, &worker, 1, TurnStatus::Done, "result 1"); // same launch/seq is idempotent
    settle(&reg, &worker, 2, TurnStatus::Done, "result 2");
    let pending = reg.pending_deliveries().unwrap();
    assert_eq!(pending.iter().map(|d| d.turn).collect::<Vec<_>>(), [1, 2]);
    let payload = to_json(&reg.result(&worker.id, false).unwrap().unwrap());
    reg.delivery_state(&[pending[0].id.clone()], DeliveryState::Claimed)
        .unwrap();
    reg.delivery_state(
        &[pending[0].id.clone(), pending[1].id.clone()],
        DeliveryState::Delivered,
    )
    .unwrap();
    reg.delivery_state(&[pending[1].id.clone()], DeliveryState::Claimed)
        .unwrap();
    assert!(reg.pending_deliveries().unwrap().is_empty());
    drop(reg);
    let reg = Registry::open(&path).unwrap();
    let raw = reg
        .with(|c| {
            c.prepare("SELECT state FROM result_routes ORDER BY rowid")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    assert_eq!(raw, ["claimed", "delivered"]);
    assert_eq!(
        to_json(&reg.result(&worker.id, false).unwrap().unwrap()),
        payload
    );
    assert!(reg.pending_deliveries().unwrap().is_empty());
}
