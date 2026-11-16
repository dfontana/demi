//! Focused coverage for send receipts and shared relaunch admission.
use super::connected_actor::ConnectedActor;
use super::*;
use demi_adapters::driver::ControlResponse;
use demi_protocol::control::AgentCommand;
use demi_protocol::control::CommandAction;
use demi_protocol::control::CommandSource;
use serde_json::json;

fn prompt_command(name: &str, action: CommandAction) -> AgentCommand {
    AgentCommand {
        name: name.into(),
        description: None,
        source: CommandSource::Extension,
        action,
    }
}

#[tokio::test]
async fn no_reply_send_preflight_validates_then_writes_follow_up() {
    let mut world = ConnectedActor::new("send-test").await;
    world
        .actor
        .send_running(
            "/custom continue".into(),
            SendMode::FollowUp,
            Origin::Demi,
            Disposition::Sent,
            None,
        )
        .await;

    assert_eq!(
        world.shim_request().await,
        json!({"op":"write", "line":"line-0"})
    );
    assert!(matches!(
        world.actor.receipts.controls.get("request-0"),
        Some(PendingControl::SendPreflight { reply: None, .. })
    ));

    world
        .actor
        .control_response(
            "request-0".into(),
            Ok(ControlResponse::Commands(vec![prompt_command(
                "custom",
                CommandAction::Prompt,
            )])),
        )
        .await;
    assert_eq!(
        world.shim_request().await,
        json!({"op":"write", "line":"line-1"})
    );
    assert!(matches!(
        world.actor.receipts.controls.get("request-1"),
        Some(PendingControl::Prompt {
            reply: None,
            disposition: Disposition::Sent,
        })
    ));
    assert_eq!(
        *world.encoded.lock().unwrap(),
        [
            HarnessCommand::GetCommands,
            HarnessCommand::Send {
                text: "/custom continue".into(),
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            },
        ]
    );

    world
        .actor
        .control_response(
            "request-1".into(),
            Ok(ControlResponse::Prompt { handled: false }),
        )
        .await;
    assert!(world.actor.receipts.controls.is_empty());
}
