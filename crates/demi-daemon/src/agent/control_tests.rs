use super::*;
use crate::agent::{
    Cmd,
    connected_actor::ConnectedActor,
    queued_file_opening,
    stdio::{INPUT_BYTES, INPUT_LINES},
};
use crate::journal::read_log;
use demi_protocol::{agent::Lifecycle, daemon::SendMode, meta::Origin};
use tokio::sync::oneshot::error::TryRecvError;

async fn pending_file_opening() -> ConnectedActor {
    let mut world = ConnectedActor::new("catalog");
    let (id, intent) = queued_file_opening(&world.actor.d, "");
    let reg = &world.actor.d.reg;
    let seq = reg.reserve_opening(&id, &intent).unwrap().unwrap();
    reg.claim_opening(&id, seq).unwrap().unwrap();
    reg.insert_launch(&id, world.actor.launch).unwrap();
    reg.set_lifecycle(&id, &Lifecycle::Running).unwrap();
    reg.take_file_opening(&id, &intent).unwrap();
    world.actor.id = id;
    world
        .actor
        .stage_project_opening(intent, Some("resolved file".into()));
    world.actor.pump_staged_input();
    assert_eq!(world.stdin_write().await, "line-0\n");
    world
}

async fn catalog(actor: &mut Actor) -> oneshot::Receiver<Result<Vec<AgentCommand>>> {
    let (reply, receipt) = oneshot::channel();
    actor.command(Cmd::Commands { reply }).await;
    receipt
}

async fn opening_reply(actor: &mut Actor, request: &str, started: bool) {
    actor
        .control_response(
            request.into(),
            Ok(ControlResponse::Prompt {
                started,
                handled: !started,
            }),
        )
        .await;
    actor.release_staged_barrier_if_done();
    actor.pump_staged_input();
}

#[tokio::test]
async fn catalog_waits_for_file_opening_start_then_its_own_receipt() {
    let mut world = pending_file_opening().await;
    let mut commands = catalog(&mut world.actor).await;
    let mut second = catalog(&mut world.actor).await;
    opening_reply(&mut world.actor, "unrelated", true).await;
    assert_eq!(commands.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(read_log(&world.journal, 0).unwrap().len(), 1);

    opening_reply(&mut world.actor, "request-0", true).await;
    assert_eq!(world.stdin_write().await, "line-1\n");
    assert_eq!(world.stdin_write().await, "line-2\n");
    world
        .actor
        .control_response("request-2".into(), Err("catalog unavailable".into()))
        .await;
    assert_eq!(
        second.try_recv().unwrap(),
        Err("catalog unavailable".into())
    );
    assert_eq!(commands.try_recv(), Err(TryRecvError::Empty));
    world
        .actor
        .control_response("request-1".into(), Ok(ControlResponse::Commands(vec![])))
        .await;
    assert_eq!(commands.try_recv().unwrap(), Ok(vec![]));
    assert_eq!(read_log(&world.journal, 0).unwrap().len(), 3);
}

#[tokio::test]
async fn live_owner_send_cannot_release_the_opening_barrier() {
    for with_held in [false, true] {
        let mut world = pending_file_opening().await;
        let actor = &mut world.actor;
        let mut commands = catalog(actor).await;
        if with_held {
            // A live Send with a held prefix goes through the staged path.
            actor
                .d
                .reg
                .set_held_prompts(
                    &actor.id,
                    &[Prompt {
                        text: "held".into(),
                        mode: SendMode::Auto,
                        origin: Origin::Human,
                        files: None,
                    }],
                )
                .unwrap();
        }
        let (reply, mut sent) = oneshot::channel();
        actor
            .command(Cmd::Send {
                conversation_generation: None,
                fenced_human: true,
                text: "later".into(),
                mode: SendMode::Auto,
                origin: Origin::Human,
                reply,
            })
            .await;
        actor.pump_staged_input();
        assert_eq!(
            read_log(&world.journal, 0).unwrap().len(),
            1,
            "with held: {with_held}"
        );
        assert_eq!(commands.try_recv(), Err(TryRecvError::Empty));
        if with_held {
            assert_eq!(sent.try_recv(), Err(TryRecvError::Empty));
        } else {
            assert!(sent.try_recv().unwrap().is_err());
        }
        opening_reply(actor, "request-0", true).await;
        assert_eq!(world.stdin_write().await, "line-1\n");
        if with_held {
            assert_eq!(world.stdin_write().await, "line-2\n");
            assert_eq!(world.stdin_write().await, "line-3\n");
        }
    }
}

#[tokio::test]
async fn refused_or_lost_file_opening_fails_catalog_without_writing_it() {
    for refused in [true, false] {
        let mut world = pending_file_opening().await;
        let mut commands = catalog(&mut world.actor).await;
        assert_eq!(commands.try_recv(), Err(TryRecvError::Empty));
        if refused {
            opening_reply(&mut world.actor, "request-0", false).await;
        } else {
            world.actor.abort_input("writer exited");
        }
        assert!(commands.try_recv().unwrap().is_err());
        assert_eq!(read_log(&world.journal, 0).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn opening_does_not_defer_other_controls_or_expand_catalog_capacity() {
    let mut world = pending_file_opening().await;
    let actor = &mut world.actor;
    let (reply, mut receipt) = oneshot::channel();
    actor.models(reply).await;
    assert!(receipt.try_recv().unwrap().is_err());

    actor
        .queue_lines(
            vec!["reserved slot".into(); INPUT_LINES - 1],
            None,
            None,
            InputPolicy::Staged,
            None,
        )
        .unwrap();
    let mut first = catalog(actor).await;
    assert_eq!(first.try_recv(), Err(TryRecvError::Empty));
    assert!(catalog(actor).await.try_recv().unwrap().is_err());
    actor.abort_input("closed");
    assert!(first.try_recv().unwrap().is_err());

    let mut world = pending_file_opening().await;
    world
        .actor
        .queue_lines(
            vec!["x".repeat(INPUT_BYTES / 2 - 1); 2],
            None,
            None,
            InputPolicy::Staged,
            None,
        )
        .unwrap();
    assert!(catalog(&mut world.actor).await.try_recv().unwrap().is_err());
}
