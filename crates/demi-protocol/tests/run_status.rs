use demi_protocol::agent::RunStatus;

#[test]
fn turn_activity_predicates_preserve_distinct_status_classes() {
    for status in [
        RunStatus::Starting,
        RunStatus::Idle,
        RunStatus::Thinking,
        RunStatus::Tool,
        RunStatus::WaitingInput,
        RunStatus::Compacting,
        RunStatus::Retrying,
        RunStatus::RateLimited,
        RunStatus::Error,
    ] {
        // Columns: mid-turn, starting-or-mid-turn, working, settled. No
        // wildcard: a new variant needs an explicit decision for every class.
        let expected = match status {
            RunStatus::Starting => [false, true, false, false],
            RunStatus::Idle => [false, false, false, true],
            RunStatus::WaitingInput => [true, true, false, false],
            RunStatus::Thinking | RunStatus::Tool | RunStatus::Compacting | RunStatus::Retrying => {
                [true, true, true, false]
            }
            RunStatus::RateLimited => [false, false, false, true],
            RunStatus::Error => [false, false, false, false],
        };
        let predicates = [
            ("is_mid_turn", status.is_mid_turn()),
            ("is_starting_or_mid_turn", status.is_starting_or_mid_turn()),
            ("is_working", status.is_working()),
            ("is_settled", status.is_settled()),
        ];
        for ((name, actual), expected) in predicates.into_iter().zip(expected) {
            assert_eq!(actual, expected, "{status:?}.{name}()");
        }
    }
}
