//! The attach lease gate: which commands it answers, and with what.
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
            let result = build(tx).refuse_during_attach(lease.as_ref(), closed, no_commands);
            if active && !(waiting && allowed_during_wait) {
                assert!(result.is_none());
                assert_error(&mut rx, expected);
                let (tx, rx) = oneshot::channel();
                drop(rx);
                assert!(
                    build(tx)
                        .refuse_during_attach(lease.as_ref(), closed, no_commands)
                        .is_none()
                );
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
        reply,
    }
}

#[test]
fn cmd_respond_can_answer_release_wait_only_before_close() {
    check_cmd(respond, true, ATTACH_LEASE_REFUSAL);
    let (tx, mut rx) = oneshot::channel();
    let command =
        respond(tx).refuse_during_attach(Some(&lease(LeaseState::Releasing)), false, no_commands);
    let Some(Cmd::Respond {
        request_id,
        native_id,
        response,
        reply,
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
            let command =
                Cmd::Commands { reply: tx }.refuse_during_attach(lease.as_ref(), closed, || {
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
                    Cmd::Commands { reply: tx }
                        .refuse_during_attach(lease.as_ref(), closed, || builtins.clone(),)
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
            let command = build(tx).refuse_during_attach(lease.as_ref(), closed, no_commands);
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
