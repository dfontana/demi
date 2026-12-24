//! Snapshot advice only: never admits a send, starts a writer, or acquires a permit.
use std::time::Duration;

use demi_protocol::authority::ProjectAuthority;
use demi_protocol::daemon::{
    DEFAULT_SEND_READY_MS, MAX_SEND_READY_MS, SendReadiness, SendReadyParams,
};
use tokio::time::{Instant, sleep_until, timeout_at};

use super::*;
use crate::agent::{ReadinessProbe, SendProbe};

const PROBE_INTERVAL: Duration = Duration::from_millis(200);

#[derive(PartialEq, Eq)]
struct Writer {
    parent: Option<AgentId>,
    launch: u32,
    generation: u32,
}

fn writer(d: &Daemon, id: &AgentId) -> Option<Writer> {
    let rec = d.reg.require_agent(id).ok()?;
    if rec.lifecycle != Lifecycle::Running
        || rec.stop_intent.is_some()
        || !d.rpc_live(id).ok()?
        || d.reg.lease(id).ok()?.is_some_and(|lease| lease.active())
        // Unlike the normal panel gate, this cannot repair a stale intent.
        || d.reg.panel_intent().ok()?.is_some_and(|intent| intent.0 == *id)
    {
        return None;
    }
    let conversation = d.reg.conversation(id).ok()?;
    let launch = d.reg.latest_launch(id).ok()??;
    (launch.exit.is_none()
        && launch.n == conversation.launch
        && launch.n >= conversation.first_launch)
        .then_some(Writer {
            parent: rec.parent_id,
            launch: launch.n,
            generation: conversation.generation,
        })
}

#[derive(PartialEq, Eq)]
struct Observation {
    sender: Writer,
    target: Writer,
    from: Option<ProjectAuthority>,
    to: Option<ProjectAuthority>,
}

fn observe(d: &Daemon, caller: &AgentId, target: &AgentId) -> Option<Observation> {
    authorize_target(d, Some(caller), target, "send to", true).ok()?;
    let sender = writer(d, caller)?;
    let recipient = writer(d, target)?;
    let (from, to) = d
        .reg
        .coordination
        .observe_send_authority(&d.reg, caller, target)
        .ok()?;
    Some(Observation {
        sender,
        target: recipient,
        from,
        to,
    })
}

pub(super) async fn check(
    d: &Daemon,
    caller: Option<&AgentId>,
    p: SendReadyParams,
) -> Result<SendReadiness, RpcError> {
    use SendReadiness::{Ready, TimedOut, Unavailable};
    let ms = p.timeout_ms.unwrap_or(DEFAULT_SEND_READY_MS);
    if !(1..=MAX_SEND_READY_MS).contains(&ms) {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            format!("timeoutMs must be 1–{MAX_SEND_READY_MS}"),
        ));
    }
    let deadline = Instant::now() + Duration::from_millis(ms);
    let Some(caller) = caller else {
        return Ok(Unavailable);
    };
    let Some(initial) = observe(d, caller, &p.id) else {
        return Ok(Unavailable);
    };
    // Do not use handle()/ask(): they can create a dormant actor.
    let Some(handle) = d.existing_handle(&p.id) else {
        return Ok(Unavailable);
    };
    let unchanged = || {
        observe(d, caller, &p.id).as_ref() == Some(&initial)
            && d.existing_handle(&p.id)
                .is_some_and(|h| h.tx.same_channel(&handle.tx))
    };
    loop {
        if !unchanged() {
            return Ok(Unavailable);
        }
        if Instant::now() >= deadline {
            return Ok(TimedOut);
        }
        let (reply, receipt) = oneshot::channel();
        let sample = ReadinessProbe {
            launch: initial.target.launch,
            reply,
        };
        match handle.probes.try_send(sample) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Sample again within the original budget; do not queue
                // readers behind a busy actor or reserve its next slot.
                sleep_until(deadline.min(Instant::now() + PROBE_INTERVAL)).await;
                continue;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Ok(Unavailable),
        }
        let observed = timeout_at(deadline, receipt).await;
        // Authority and sender/target writer evidence must survive the await,
        // even if the old actor answered or the probe itself timed out.
        if !unchanged() {
            return Ok(Unavailable);
        }
        match observed {
            Ok(Ok(SendProbe::Ready)) => return Ok(Ready),
            Ok(Ok(SendProbe::Blocked)) => {
                sleep_until(deadline.min(Instant::now() + PROBE_INTERVAL)).await;
            }
            Err(_) => return Ok(TimedOut),
            _ => return Ok(Unavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Handle;
    use crate::daemon::test_support::{director_record, install_handle, record, scratch_daemon};

    struct World {
        _temp: tempfile::TempDir,
        d: Arc<Daemon>,
        sender: AgentId,
        target: AgentId,
        probes: mpsc::Receiver<ReadinessProbe>,
    }

    impl World {
        fn new() -> Self {
            let (_temp, d) = scratch_daemon();
            let mut sender = director_record("director".into());
            let mut target = record("lead".into());
            target.parent_id = Some(sender.id.clone());
            target.spec.parent_id.clone_from(&target.parent_id);
            let (source, _sender_commands) = Handle::stub_live_writer();
            let (mut recipient, _commands) = Handle::stub_live_writer();
            let (tx, probes) = mpsc::channel(1);
            recipient.probes = tx;
            for (a, h) in [(&mut sender, source), (&mut target, recipient)] {
                a.lifecycle = Lifecycle::Running;
                d.reg.insert_agent(a).unwrap();
                d.reg.insert_launch(&a.id, 1).unwrap();
                install_handle(&d, a.id.clone(), h);
            }
            Self {
                _temp,
                d,
                sender: sender.id,
                target: target.id,
                probes,
            }
        }
    }

    async fn reply(probes: &mut mpsc::Receiver<ReadinessProbe>) -> oneshot::Sender<SendProbe> {
        let Some(ReadinessProbe { launch: 1, reply }) = probes.recv().await else {
            panic!("expected a passive probe of the original writer");
        };
        reply
    }

    #[tokio::test(start_paused = true)]
    async fn passive_probes_wait_for_the_gate_or_timeout_without_spawning() {
        let World {
            d,
            sender,
            target,
            mut probes,
            _temp,
        } = World::new();
        let params = SendReadyParams {
            id: target.clone(),
            timeout_ms: Some(1_000),
        };
        assert_eq!(
            check(&d, None, params.clone()).await.unwrap(),
            SendReadiness::Unavailable
        );
        assert_eq!(
            check(&d, Some(&target), params.clone()).await.unwrap(),
            SendReadiness::Unavailable
        );
        let unrelated = record("unrelated".into());
        d.reg.insert_agent(&unrelated).unwrap();
        assert_eq!(
            check(&d, Some(&unrelated.id), params.clone())
                .await
                .unwrap(),
            SendReadiness::Unavailable
        );
        assert!(d.existing_handle(&unrelated.id).is_none());
        assert!(probes.try_recv().is_err());
        let (observed, ()) = tokio::join!(check(&d, Some(&sender), params.clone()), async {
            reply(&mut probes).await.send(SendProbe::Blocked).unwrap();
            reply(&mut probes).await.send(SendProbe::Ready).unwrap();
        });
        assert_eq!(observed.unwrap(), SendReadiness::Ready);
        let short = SendReadyParams {
            timeout_ms: Some(50),
            ..params
        };
        let (observed, ()) = tokio::join!(check(&d, Some(&sender), short), async {
            reply(&mut probes).await.send(SendProbe::Blocked).unwrap();
        });
        assert_eq!(observed.unwrap(), SendReadiness::TimedOut);
        assert!(probes.try_recv().is_err());
        assert!(d.reg.held_prompts(&target).unwrap().is_empty());
    }

    #[tokio::test]
    async fn discards_a_ready_sample_after_sender_or_target_writer_changes() {
        for change_sender in [true, false] {
            let World {
                d,
                sender,
                target,
                mut probes,
                _temp,
            } = World::new();
            let params = SendReadyParams {
                id: target.clone(),
                timeout_ms: None,
            };
            let changed = if change_sender { &sender } else { &target };
            let (observed, ()) = tokio::join!(check(&d, Some(&sender), params), async {
                let receipt = reply(&mut probes).await;
                d.reg.set_launch_exit(changed, 1, &json!({})).unwrap();
                d.reg.insert_launch(changed, 2).unwrap();
                receipt.send(SendProbe::Ready).unwrap();
            });
            assert_eq!(observed.unwrap(), SendReadiness::Unavailable);
        }
    }

    #[tokio::test]
    async fn takeover_discards_old_samples_and_limits_new_ones_to_the_same_branch() {
        let World {
            d,
            sender,
            target,
            mut probes,
            _temp,
        } = World::new();
        let params = SendReadyParams {
            id: target.clone(),
            timeout_ms: None,
        };
        let (observed, ()) = tokio::join!(check(&d, Some(&sender), params.clone()), async {
            let receipt = reply(&mut probes).await;
            let take = TakeParams {
                lead_id: target.clone(),
                director_id: sender.clone(),
                expected_revision: 0,
                operation_id: crate::util::ulid(),
                expected_open_request_id: None,
            };
            let (_, changed) = d
                .reg
                .transfer_authority(&Transfer::TakeQuiet(&take), None)
                .unwrap();
            assert!(changed);
            receipt.send(SendProbe::Ready).unwrap();
        });
        assert_eq!(observed.unwrap(), SendReadiness::Unavailable);
        assert_eq!(
            check(&d, Some(&sender), params.clone()).await.unwrap(),
            SendReadiness::Unavailable
        );
        assert!(probes.try_recv().is_err());

        // The same target remains reachable to its child inside the exact
        // same owner branch; the external director cannot observe its gate.
        let mut child = record("child".into());
        child.parent_id = Some(target.clone());
        child.spec.parent_id.clone_from(&child.parent_id);
        child.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&child).unwrap();
        d.reg.insert_launch(&child.id, 1).unwrap();
        let (handle, _child_commands) = Handle::stub_live_writer();
        install_handle(&d, child.id.clone(), handle);
        let (observed, ()) = tokio::join!(check(&d, Some(&child.id), params.clone()), async {
            reply(&mut probes).await.send(SendProbe::Ready).unwrap();
        });
        assert_eq!(observed.unwrap(), SendReadiness::Ready);

        // After Hand back, work with an earlier private audience is not
        // observable through the readiness check, even inside the branch.
        let p = HandbackQuietParams {
            lead_id: target.clone(),
            director_id: sender.clone(),
            expected_revision: 1,
            operation_id: crate::util::ulid(),
        };
        d.reg
            .transfer_with_work(
                &Transfer::HandbackLive(&p),
                None,
                std::slice::from_ref(&target),
            )
            .unwrap();
        assert!(d.reg.protected_work(&target).unwrap());
        assert_eq!(
            check(&d, Some(&child.id), params).await.unwrap(),
            SendReadiness::Unavailable
        );
        assert!(probes.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn overlapping_probes_are_bounded_and_leave_the_command_mailbox_empty() {
        let w = World::new();
        let (mut writer, commands) = Handle::stub_live_writer();
        let (tx, mut probes) = mpsc::channel(1);
        writer.probes = tx;
        install_handle(&w.d, w.target.clone(), writer);
        let params = SendReadyParams {
            id: w.target,
            timeout_ms: Some(400),
        };
        let (a, b) = tokio::join!(
            check(&w.d, Some(&w.sender), params.clone()),
            check(&w.d, Some(&w.sender), params),
        );
        assert_eq!(a.unwrap(), SendReadiness::TimedOut);
        assert_eq!(b.unwrap(), SendReadiness::TimedOut);
        assert!(commands.is_empty());
        assert_eq!(probes.len(), 1);
        assert!(reply(&mut probes).await.is_closed());
    }

    #[tokio::test]
    async fn dropping_the_check_cancels_the_receipt_without_more_probes() {
        let World {
            d,
            sender,
            target,
            mut probes,
            _temp,
        } = World::new();
        let mut check = Box::pin(check(
            &d,
            Some(&sender),
            SendReadyParams {
                id: target,
                timeout_ms: None,
            },
        ));
        let receipt = tokio::select! {
            receipt = reply(&mut probes) => receipt,
            outcome = &mut check => panic!("probe ended early: {outcome:?}"),
        };
        drop(check);
        assert!(receipt.is_closed());
        assert!(probes.try_recv().is_err());
    }
}
