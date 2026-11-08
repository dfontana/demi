use demi_protocol::agent::{AutoPark, Lifecycle, Role, RunStatus, StopReason};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::Timestamp;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fmt::Debug;

fn assert_wire<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: T, wire: Value) {
    assert_eq!(serde_json::to_value(&value).unwrap(), wire);
    assert_eq!(serde_json::from_value::<T>(wire).unwrap(), value);
}

#[test]
fn role_labels_match_every_wire_variant() {
    for (role, label) in [(Role::Director, "director"), (Role::Worker, "worker")] {
        assert_eq!(role.as_str(), label);
        assert_wire(role, json!(label));
    }
}

#[test]
fn run_status_labels_match_every_wire_variant() {
    for (status, label) in [
        (RunStatus::Starting, "starting"),
        (RunStatus::Idle, "idle"),
        (RunStatus::Thinking, "thinking"),
        (RunStatus::Tool, "tool"),
        (RunStatus::WaitingInput, "waiting_input"),
        (RunStatus::Compacting, "compacting"),
        (RunStatus::Retrying, "retrying"),
        (RunStatus::RateLimited, "rate_limited"),
        (RunStatus::Error, "error"),
    ] {
        assert_eq!(status.as_str(), label);
        assert_wire(status, json!(label));
    }
}

#[test]
fn turn_status_labels_match_every_wire_variant() {
    for (status, label) in [
        (TurnStatus::Done, "done"),
        (TurnStatus::Error, "error"),
        (TurnStatus::Aborted, "aborted"),
        (TurnStatus::RateLimited, "rate_limited"),
        (TurnStatus::Interrupted, "interrupted"),
    ] {
        assert_eq!(status.as_str(), label);
        assert_wire(status, json!(label));
    }
}

#[test]
fn lifecycle_labels_match_every_wire_state_without_payload_details() {
    for (lifecycle, wire) in [
        (Lifecycle::Queued, json!({"state": "queued"})),
        (Lifecycle::Starting, json!({"state": "starting"})),
        (Lifecycle::Running, json!({"state": "running"})),
        (Lifecycle::Parked { auto: None }, json!({"state": "parked"})),
        (
            Lifecycle::Parked {
                auto: Some(AutoPark {
                    idle_minutes: 20,
                    at: Timestamp(42),
                }),
            },
            json!({"state": "parked", "auto": {"idleMinutes": 20, "at": 42}}),
        ),
        (
            Lifecycle::Stopped(StopReason::User),
            json!({"state": "stopped", "reason": "user"}),
        ),
        (
            Lifecycle::Stopped(StopReason::RateLimited { resets_at: None }),
            json!({"state": "stopped", "reason": "rate_limited"}),
        ),
        (
            Lifecycle::Stopped(StopReason::RateLimited {
                resets_at: Some(Timestamp(123)),
            }),
            json!({"state": "stopped", "reason": "rate_limited", "resetsAt": 123}),
        ),
        (Lifecycle::Attached, json!({"state": "attached"})),
        (Lifecycle::Exited, json!({"state": "exited"})),
        (
            Lifecycle::Interrupted { reason: None },
            json!({"state": "interrupted"}),
        ),
        (
            Lifecycle::Interrupted {
                reason: Some("exit 1\nmore".into()),
            },
            json!({"state": "interrupted", "reason": "exit 1\nmore"}),
        ),
        (
            Lifecycle::Failed {
                message: "spawn failed".into(),
            },
            json!({"state": "failed", "message": "spawn failed"}),
        ),
    ] {
        assert_eq!(lifecycle.as_str(), wire["state"].as_str().unwrap());
        assert_wire(lifecycle, wire);
    }
}
