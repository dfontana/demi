use super::super::connected_actor::ConnectedActor;
use super::super::send::InputPolicy;
use super::super::{Dir, Prompt};
use super::*;
use crate::authority::Action;
use crate::daemon::test_support::{FakeDriver, director_record, question, record};
use crate::registry::Transfer;
use crate::util::ulid;
use demi_adapters::driver::ControlResponse;
use demi_protocol::authority::{AuthorityFence, HandbackQuietParams, TakeParams};
use demi_protocol::daemon::{Disposition, SendMode};
use demi_protocol::interaction::CloseOutcome;
use demi_protocol::meta::Origin;
use tokio::sync::oneshot;

fn connected_project() -> ConnectedActor {
    let director = director_record("director".into());
    let mut lead = record("lead".into());
    lead.parent_id = Some(director.id.clone());
    lead.spec.parent_id = Some(director.id.clone());
    let w = ConnectedActor::for_agent(lead);
    w.actor.d.reg.insert_agent(&director).unwrap();
    w
}

fn mark_protected(a: &Actor) {
    let reg = &a.d.reg;
    let p = reg.authority(&a.id).unwrap().unwrap();
    let (take, changed) = reg
        .transfer_authority(
            &Transfer::Take(&TakeParams {
                director_id: p.director_id.clone(),
                lead_id: a.id.clone(),
                expected_revision: p.revision,
                operation_id: ulid(),
                expected_open_request_id: None,
            }),
            None,
        )
        .unwrap();
    assert!(changed);
    assert!(
        reg.transfer_with_work(
            &Transfer::HandbackLive(&HandbackQuietParams {
                director_id: p.director_id,
                lead_id: a.id.clone(),
                expected_revision: take.authority.revision,
                operation_id: ulid(),
            }),
            None,
            std::slice::from_ref(&a.id),
        )
        .unwrap()
        .1
    );
    assert!(is_protected(a));
}

fn is_protected(a: &Actor) -> bool {
    a.d.reg.protected_work(&a.id).unwrap()
}

fn prompt(text: &str) -> Prompt {
    Prompt {
        files: None,
        text: text.into(),
        mode: SendMode::FollowUp,
        origin: Origin::Human,
    }
}

async fn state(a: &mut Actor, id: &str, quiescent: bool) {
    a.control_response(
        id.into(),
        Ok(ControlResponse::SessionState {
            model: None,
            thinking: None,
            session_name: None,
            session_file: None,
            quiescent,
        }),
    )
    .await;
}

#[tokio::test]
async fn admitted_launch_permit_ends_at_queued_admission_not_consumption() {
    let mut w = connected_project();
    let a = &mut w.actor;
    a.launch_coordination =
        a.d.reg
            .coordination
            .pending_launch(&a.d.reg, &a.id)
            .unwrap();
    assert!(a.launch_coordination.is_some());
    a.codec = Some(Box::new(FakeDriver {
        busy: true,
        ..Default::default()
    }));
    a.send_running(
        prompt("queued named work"),
        Disposition::Sent,
        None,
        InputPolicy::Staged,
    );
    a.release_launch_coordination();
    assert!(
        a.launch_coordination.is_some(),
        "staged input still needs admission"
    );
    a.pump_staged_input();
    assert_eq!(w.stdin_write().await, "line-0\n");
    let a = &mut w.actor;
    a.release_launch_coordination();
    assert!(
        a.launch_coordination.is_some(),
        "a successful stdin write isn't admission"
    );
    a.control_response(
        "request-0".into(),
        Ok(ControlResponse::Prompt {
            handled: false,
            started: false,
        }),
    )
    .await;
    assert!(
        a.pending_prompts.contains("request-0"),
        "queued work hasn't been consumed"
    );
    assert!(a.runtime().driver_busy);
    a.release_launch_coordination();
    assert!(
        a.launch_coordination.is_none(),
        "native admission, not run completion, releases the launch permit"
    );
    assert!(
        !a.clean_protection_candidate(),
        "queued work remains protected"
    );
}

#[tokio::test]
async fn finish_waits_for_native_queue_and_receipts_then_clears_idle_protection() {
    let mut w = connected_project();
    let a = &mut w.actor;
    mark_protected(a);
    let request = question("late-private", &a.id, 0);
    a.d.reg.open_request(&request, a.launch).unwrap();
    a.receipts
        .delivery
        .insert("push".into(), oneshot::channel().0.into());
    a.finish_protection(true).await;
    assert!(w.encoded.lock().unwrap().is_empty());
    a.receipts.delivery.clear();
    a.finish_protection(false).await;
    assert!(is_protected(a));
    assert!(matches!(
        &w.encoded.lock().unwrap()[..],
        [HarnessCommand::GetState]
    ));
    assert_eq!(w.stdin_write().await, "line-0\n");
    let a = &mut w.actor;
    state(a, "request-0", false).await;
    a.finish_protection(false).await;
    assert!(is_protected(a), "nonempty/unconfirmed native queue");
    assert_eq!(
        w.encoded.lock().unwrap().len(),
        1,
        "don't busy-loop refused/nonempty state probes"
    );
    state(a, "later-request", true).await;
    a.finish_protection(false).await;
    assert!(
        is_protected(a),
        "the durable open request still owns protection"
    );
    a.d.reg
        .close_request(&request.id, CloseOutcome::Cancelled)
        .unwrap();
    a.status = RunStatus::WaitingInput;
    a.finish_protection(false).await;
    assert!(
        !is_protected(a),
        "stale WaitingInput cannot strand a proved-clean actor"
    );
    assert!(a.d.reg.protected_history(&a.id).unwrap());
}

#[tokio::test]
async fn quiet_actor_rechecks_after_handoff_and_does_not_release_in_start_or_drain() {
    let mut w = connected_project();
    let a = &mut w.actor;
    state(a, "state", true).await;
    a.finish_protection(false).await;
    assert!(!a.protection.boundary.may_continue());
    assert!(
        w.encoded.lock().unwrap().is_empty(),
        "no protection-specific probe while unmarked"
    );
    // The transfer read a conservative busy snapshot before the actor's
    // clean update. Its wake must still run the clean check once more.
    mark_protected(a);
    a.finish_protection(false).await;
    assert!(is_protected(a));
    a.finish_protection(true).await;
    assert!(!is_protected(a));
    a.begin_protected_activity();
    assert!(a.protection.boundary.may_continue());
    mark_protected(a);
    a.rpc_live.store(false, Ordering::Relaxed);
    a.finish_protection(false).await;
    assert!(
        is_protected(a),
        "no release during stdout drain with a surviving connection"
    );
    a.conn = None;
    a.codec = None;
    let reg = &a.d.reg;
    reg.set_lifecycle(&a.id, &Lifecycle::Starting).unwrap();
    a.finish_protection(false).await;
    assert!(is_protected(a), "pre-launch none isn't writer-stop proof");
    let reg = &a.d.reg;
    reg.set_lifecycle(&a.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    reg.set_held_prompts(&a.id, &[prompt("held private input")])
        .unwrap();
    a.finish_protection(false).await;
    assert!(
        is_protected(a),
        "protected held input is not replayed or released"
    );
    a.d.reg.set_held_prompts(&a.id, &[]).unwrap();
    a.finish_protection(false).await;
    assert!(!is_protected(a));
}

#[tokio::test]
async fn finishing_waits_for_the_permit_and_rechecks_when_it_drops() {
    let mut w = connected_project();
    let a = &mut w.actor;
    mark_protected(a);
    state(a, "state", true).await;
    let authority = a.d.reg.authority(&a.id).unwrap().unwrap();
    let permit =
        a.d.reg
            .coordination
            .admit(
                &a.d.reg,
                None,
                &a.id,
                Action::Respond {
                    fence: Some(&AuthorityFence {
                        lead_id: a.id.clone(),
                        revision: authority.revision,
                    }),
                },
            )
            .unwrap();
    a.finish_protection(true).await;
    assert!(is_protected(a));
    assert!(
        !a.protection.boundary.may_continue(),
        "locally clean; the admission permit still owns the durable marker"
    );
    drop(permit);
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        a.protection.boundary.recheck.notified(),
    )
    .await
    .unwrap();
    a.finish_protection(true).await;
    assert!(!is_protected(a));
}

#[tokio::test(start_paused = true)]
async fn dormant_recheck_retries_pending_terminal_proof_without_relaunching() {
    let w = connected_project();
    let d = w.actor.d.clone();
    let id = w.actor.id.clone();
    mark_protected(&w.actor);
    d.reg
        .set_lifecycle(&id, &Lifecycle::Parked { auto: None })
        .unwrap();
    // Simulate a restart preserving the last run status for display and
    // encountering an old guard that hasn't published its exact stop proof.
    d.reg.set_status(&id, RunStatus::Compacting).unwrap();
    let dir = d.cfg.paths.agent_dir(&id);
    std::fs::create_dir_all(&dir).unwrap();
    let lock = crate::writer::try_lock(&dir).unwrap();
    crate::writer::arm(&lock, &dir, "headless-1").unwrap();
    drop(lock);
    assert!(d.writer_busy(&id).unwrap(), "free lock without stop proof");
    // The fake harness rejects any process launch. Start only a dormant actor.
    let handle = d.handle(&id).unwrap();
    handle.recheck_protected_work();
    let (reply, replied) = oneshot::channel();
    assert!(
        handle
            .tx
            .send(super::super::Cmd::Transcript {
                before: None,
                limit: 0,
                reply
            })
            .is_ok()
    );
    assert!(replied.await.unwrap().is_none());
    tokio::task::yield_now().await;
    assert!(d.reg.protected_work(&id).unwrap());
    let lock = crate::writer::try_lock(&dir).unwrap();
    crate::writer::resolve(&lock, &dir, "headless-1", crate::writer::Proof::NoSpawn).unwrap();
    drop(lock);
    // No new command or Notify arrives after proof: the existing tick must
    // wake the parked actor, and it must not start a writer.
    tokio::time::timeout(AUTO_PARK_RECHECK * 2, async {
        while d.reg.protected_work(&id).unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert!(!handle.rpc_live());
    assert_eq!(d.reg.conversation(&id).unwrap().launch, 1);
    assert_eq!(
        d.reg.require_agent(&id).unwrap().lifecycle,
        Lifecycle::Parked { auto: None }
    );
    d.begin_shutdown();
    handle.shutdown_done().wait_for(|done| *done).await.unwrap();
}

#[tokio::test]
async fn an_outer_settlement_is_required_even_if_driver_probe_reports_idle() {
    let mut w = connected_project();
    let a = &mut w.actor;
    a.codec = Some(Box::new(demi_adapters::pi::PiCodec::new(
        a.id.clone(),
        a.launch,
        "test",
        "/unused",
    )));
    mark_protected(a);
    a.record_frame(Dir::Out, br#"{"type":"agent_start"}"#.to_vec())
        .await;
    a.status = RunStatus::Idle; // Simulate a prematurely quiet display/probe.
    assert!(!a.clean_protection_candidate());
    a.record_frame(Dir::Out, br#"{"type":"agent_end","messages":[]}"#.to_vec())
        .await;
    assert!(!a.clean_protection_candidate());
    a.record_frame(Dir::Out, br#"{"type":"agent_settled"}"#.to_vec())
        .await;
    assert_eq!(
        a.protection.settled_generation,
        a.codec.as_ref().unwrap().run_generation()
    );
    assert!(
        is_protected(a),
        "the persisted settlement precedes protection release"
    );
    let reg = &a.d.reg;
    assert!(
        reg.result(&a.id, false).unwrap().is_some(),
        "owner can read the settlement"
    );
    assert!(
        reg.result_visible(&a.id, false, Some(&"director".into()))
            .unwrap()
            .is_none(),
        "handback does not expose a protected settlement"
    );
    let deliveries = reg.pending_deliveries().unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].worker_id, a.id);
    assert!(
        deliveries[0].parent_id.is_none(),
        "no push route to the director"
    );
}
