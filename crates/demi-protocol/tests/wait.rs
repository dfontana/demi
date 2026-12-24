use demi_protocol::delivery::{WaitParams, WaitResult};
use serde_json::{from_value, json, to_value};

#[test]
fn wait_steer_fields_are_additive_and_omit_false() {
    let legacy_params = json!({"timeoutMs": 0});
    let params: WaitParams = from_value(legacy_params.clone()).unwrap();
    assert!(!params.wake_on_steer);
    assert_eq!(to_value(params).unwrap(), legacy_params);
    let params: WaitParams = from_value(json!({"wakeOnSteer": true})).unwrap();
    assert!(params.wake_on_steer);
    assert_eq!(to_value(params).unwrap(), json!({"wakeOnSteer": true}));

    let legacy_result = json!({"deliveries": [], "renderedResults": ""});
    let mut result: WaitResult = from_value(legacy_result.clone()).unwrap();
    assert!(!result.agent_message);
    assert_eq!(to_value(&result).unwrap(), legacy_result);
    result.agent_message = true;
    assert_eq!(
        to_value(result).unwrap(),
        json!({"deliveries": [], "renderedResults": "", "agentMessage": true})
    );
}
