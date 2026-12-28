//! Admission gates: which commands they answer, in what order, and with what proof.
use super::connected_actor::ConnectedActor;
use super::policy::ATTACH_LEASE_REFUSAL;
use super::*;
use demi_protocol::acp::{CreateElicitationResponse, ElicitationAction};
use demi_protocol::control::CommandAction;
use demi_protocol::control::CommandSource;
use demi_protocol::ids::RequestId;
use tokio::sync::oneshot::error::TryRecvError;

const DIRECTOR_ERROR: &str =
    "director has an active attach lease; return it to Demi before replacing its session";

fn lease(state: LeaseState) -> Lease {
    Lease {
        status: AttachStatus {
            lease_id: "lease".into(),
            state,
            zmx_session: "test-zmx".into(),
            started_at: Timestamp(0),
            notice: None,
        },
        exit: "unused".into(),
        force: false,
        since: None,
    }
}

fn leases() -> Vec<Option<Lease>> {
    vec![
        None,
        Some(lease(LeaseState::Releasing)),
        Some(lease(LeaseState::Attached)),
        Some(lease(LeaseState::Completed)),
    ]
}

fn admit_attach(
    command: Cmd,
    lease: Option<&Lease>,
    closed: bool,
    builtin_commands: impl FnOnce() -> Vec<AgentCommand>,
) -> Option<Cmd> {
    let gate = command.policy().attach;
    command.admit_attach(gate, lease, closed, &mut None, builtin_commands)
}

fn no_commands() -> Vec<AgentCommand> {
    panic!("builtin commands must only be requested for Commands under an active lease")
}

fn assert_error<T>(rx: &mut oneshot::Receiver<Result<T>>, expected: &str) {
    match rx.try_recv() {
        Ok(Err(error)) => assert_eq!(error, expected),
        _ => panic!("expected a refusal reply, not success or a dropped sender"),
    }
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
}

fn assert_preserved<T>(command: Option<Cmd>, rx: &mut oneshot::Receiver<T>) {
    let command = command.expect("command must bypass refusal");
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    drop(command);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
}

fn check_cmd<T>(
    build: impl Fn(oneshot::Sender<Result<T>>) -> Cmd,
    allowed_during_wait: bool,
    expected: &str,
) {
    for lease in leases() {
        for closed in [false, true] {
            let active = lease.as_ref().is_some_and(Lease::active);
            let waiting = !closed
                && lease
                    .as_ref()
                    .is_some_and(|l| l.status.state == LeaseState::Releasing);
            let (tx, mut rx) = oneshot::channel();
            let result = admit_attach(build(tx), lease.as_ref(), closed, no_commands);
            if active && !(waiting && allowed_during_wait) {
                assert!(result.is_none());
                assert_error(&mut rx, expected);
                let (tx, rx) = oneshot::channel();
                drop(rx);
                assert!(admit_attach(build(tx), lease.as_ref(), closed, no_commands).is_none());
            } else {
                assert_preserved(result, &mut rx);
            }
        }
    }
}

macro_rules! cmd_test {
    ($name:ident, $reply:ident, $command:expr) => {
        #[test]
        fn $name() {
            check_cmd(|$reply| $command, false, ATTACH_LEASE_REFUSAL);
        }
    };
}

cmd_test!(
    cmd_send,
    reply,
    Cmd::Send {
        conversation_generation: None,
        fenced_human: false,
        text: "message".into(),
        mode: SendMode::Steer,
        origin: Origin::Demi,
        reply,
    }
);

#[test]
fn cmd_retire_director_has_distinct_refusal() {
    check_cmd(|reply| Cmd::RetireDirector { reply }, false, DIRECTOR_ERROR);
}

fn respond(reply: oneshot::Sender<Result<()>>) -> Cmd {
    Cmd::Respond {
        request_id: RequestId("request".into()),
        native_id: "native".into(),
        response: InteractionResponse::Elicitation(CreateElicitationResponse::new(
            ElicitationAction::Cancel,
        )),
        outcome: None,
        reply,
    }
}

#[test]
fn cmd_interrupt_can_end_release_wait_only_before_close() {
    check_cmd(
        |reply| Cmd::Interrupt {
            conversation_generation: None,
            reply,
        },
        true,
        ATTACH_LEASE_REFUSAL,
    );
}

#[test]
fn cmd_respond_can_answer_release_wait_only_before_close() {
    check_cmd(respond, true, ATTACH_LEASE_REFUSAL);
    let (tx, mut rx) = oneshot::channel();
    let command = admit_attach(
        respond(tx),
        Some(&lease(LeaseState::Releasing)),
        false,
        no_commands,
    );
    let Some(Cmd::Respond {
        request_id,
        native_id,
        response,
        reply,
        ..
    }) = command
    else {
        panic!("response must be passed through intact");
    };
    assert_eq!(request_id.0, "request");
    assert_eq!(native_id, "native");
    assert_eq!(
        response,
        InteractionResponse::Elicitation(
            CreateElicitationResponse::new(ElicitationAction::Cancel,)
        )
    );
    reply.send(Ok(())).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Ok(()))));
}

#[test]
fn cmd_commands_returns_builtins_only_while_lease_active() {
    let builtins = vec![AgentCommand {
        name: "model".into(),
        description: None,
        source: CommandSource::Builtin,
        action: CommandAction::Model,
    }];
    for lease in leases() {
        for closed in [false, true] {
            let active = lease.as_ref().is_some_and(Lease::active);
            let (tx, mut rx) = oneshot::channel();
            let command = admit_attach(Cmd::Commands { reply: tx }, lease.as_ref(), closed, || {
                assert!(active);
                builtins.clone()
            });
            if active {
                assert!(command.is_none());
                assert_eq!(rx.try_recv().unwrap().unwrap(), builtins);
                assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
                let (tx, rx) = oneshot::channel();
                drop(rx);
                assert!(
                    admit_attach(Cmd::Commands { reply: tx }, lease.as_ref(), closed, || {
                        builtins.clone()
                    })
                    .is_none()
                );
            } else {
                assert_preserved(command, &mut rx);
            }
        }
    }
}

fn check_bypass<T>(build: impl Fn(oneshot::Sender<T>) -> Cmd) {
    for lease in leases() {
        for closed in [false, true] {
            let (tx, mut rx) = oneshot::channel();
            let command = admit_attach(build(tx), lease.as_ref(), closed, no_commands);
            assert_preserved(command, &mut rx);
        }
    }
}

#[test]
fn cmd_transcript_bypasses_refusal() {
    check_bypass(|reply| Cmd::Transcript {
        before: None,
        limit: 10,
        reply,
    });
}

fn rpc_command(
    command: Cmd,
    require_eligible: bool,
) -> (Cmd, oneshot::Receiver<AdmissionRejection>) {
    let (rejected, rejection) = oneshot::channel();
    (
        Cmd::Rpc {
            command: Box::new(command),
            require_eligible,
            rejected,
        },
        rejection,
    )
}

#[tokio::test]
async fn tree_skip_precedes_idle_reset_and_attach_precedes_the_panel_fence() {
    let mut w = ConnectedActor::new("fenced");
    let a = &mut w.actor;
    a.attach.lease = Some(lease(LeaseState::Releasing));
    assert!(
        a.d.reg
            .begin_panel_intent(&a.id, a.launch, "panel")
            .unwrap()
    );
    a.status = RunStatus::Thinking;
    let idle = Some(Instant::now());
    a.idle_since = idle;

    let (reply, receipt) = oneshot::channel();
    let (cmd, rejected) = rpc_command(
        Cmd::Interrupt {
            conversation_generation: None,
            reply,
        },
        true,
    );
    a.command(cmd).await;
    assert_eq!(
        rejected.await.unwrap(),
        AdmissionRejection::Skipped("agent is stopping or changing writers")
    );
    assert!(receipt.await.is_err());
    assert_eq!(a.idle_since, idle);

    let (reply, page) = oneshot::channel();
    a.command(Cmd::Transcript {
        before: None,
        limit: 6,
        reply,
    })
    .await;
    assert!(page.await.unwrap().is_some());
    assert_eq!(a.idle_since, idle);

    let (cmd, rejected) = rpc_command(
        Cmd::Stop {
            mode: StopMode::Kill,
            conversation_generation: None,
            reply: oneshot::channel().0,
        },
        false,
    );
    a.command(cmd).await;
    assert_eq!(
        rejected.await.unwrap(),
        AdmissionRejection::Refused(ATTACH_LEASE_REFUSAL)
    );
    assert!(a.stopping.is_none());
    assert_eq!(a.idle_since, None);

    for (closed, reason) in [
        (false, "panel job in progress or outcome unknown"),
        (true, ATTACH_LEASE_REFUSAL),
    ] {
        a.attach.closed = closed;
        let (reply, receipt) = oneshot::channel();
        let (cmd, rejected) = rpc_command(
            Cmd::Interrupt {
                conversation_generation: None,
                reply,
            },
            false,
        );
        a.command(cmd).await;
        assert_eq!(rejected.await.unwrap(), AdmissionRejection::Refused(reason));
        assert!(receipt.await.is_err());
    }
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());
}

#[tokio::test]
async fn direct_resume_with_a_live_writer_refuses_before_trying_to_relaunch() {
    let mut w = ConnectedActor::new("resume-live");
    let a = &mut w.actor;
    for expected in ["the agent is running", AGENT_STOPPING] {
        if expected == AGENT_STOPPING {
            // The row is already Stopped, but its rate-limited writer is
            // still connected. Its stop must beat any decision from the row.
            a.begin_rate_limit_stop();
        }
        let (reply, receipt) = oneshot::channel();
        let (cmd, rejected) = rpc_command(
            Cmd::Resume {
                owner: false,
                repair: false,
                confirm: None,
                reply,
            },
            false,
        );
        a.command(cmd).await;
        assert_eq!(
            rejected.await.unwrap(),
            AdmissionRejection::Refused(expected)
        );
        assert!(receipt.await.is_err());
        assert!(a.d.reg.queue().unwrap().is_empty());
        assert_eq!(a.d.reg.latest_launch(&a.id).unwrap().unwrap().n, 1);
    }
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());
}

#[tokio::test]
async fn repair_may_cross_the_panel_gate_only_for_its_dormant_generation() {
    for (live, matching_generation) in [(true, true), (false, false), (false, true)] {
        let mut w = ConnectedActor::new("repair");
        let a = &mut w.actor;
        if !live {
            a.conn = None;
            a.rpc_live.store(false, Ordering::Relaxed);
            a.d.reg
                .set_lifecycle(&a.id, &Lifecycle::Interrupted { reason: None })
                .unwrap();
        }
        let panel_launch = if matching_generation {
            a.launch
        } else {
            a.launch + 1
        };
        assert!(
            a.d.reg
                .begin_panel_intent(&a.id, panel_launch, "panel")
                .unwrap()
        );
        let (reply, receipt) = oneshot::channel();
        let (cmd, rejected) = rpc_command(
            Cmd::Resume {
                owner: true,
                repair: true,
                confirm: None,
                reply,
            },
            false,
        );
        a.command(cmd).await;
        if !live && matching_generation {
            // Passing the gate isn't proof that the writer can be repaired.
            // This fixture supplies no proof, so the handler still won't launch.
            assert!(rejected.await.is_err());
            assert!(matches!(
                receipt.await.unwrap().unwrap_err(),
                crate::recovery::ResumeError::Unconfirmed(reason)
                    if reason == "panel job lacks settlement or exact writer proof"
            ));
        } else {
            assert_eq!(
                rejected.await.unwrap(),
                AdmissionRejection::Refused("panel job in progress or outcome unknown")
            );
            assert!(receipt.await.is_err());
        }
        assert_eq!(a.d.reg.panel_intent().unwrap().unwrap().1, panel_launch);
        assert!(a.d.reg.queue().unwrap().is_empty());
        assert_eq!(a.d.reg.latest_launch(&a.id).unwrap().unwrap().n, 1);
        assert!(w.encoded.lock().unwrap().is_empty());
    }
}
