use demi_protocol::agent::{AutoPark, Lifecycle, StopReason};
use demi_protocol::ids::Timestamp;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fmt::Debug;

fn assert_wire<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: T, wire: Value) {
    assert_eq!(serde_json::to_value(&value).unwrap(), wire);
    assert_eq!(serde_json::from_value::<T>(wire).unwrap(), value);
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
