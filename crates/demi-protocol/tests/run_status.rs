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
        // Columns: mid-turn, starting-or-mid-turn, blocks-compaction,
        // needs-interrupt-before-park, settled. No wildcard: a new variant
        // needs an explicit decision for every class.
        let expected = match status {
            RunStatus::Starting => [false, true, false, false, false],
            RunStatus::Idle => [false, false, false, false, true],
            RunStatus::Thinking
            | RunStatus::Tool
            | RunStatus::WaitingInput
            | RunStatus::Compacting
            | RunStatus::Retrying => [true, true, true, true, false],
            RunStatus::RateLimited => [false, false, false, true, true],
            RunStatus::Error => [false, false, true, true, false],
        };
        let predicates = [
            ("is_mid_turn", status.is_mid_turn()),
            ("is_starting_or_mid_turn", status.is_starting_or_mid_turn()),
            ("blocks_compaction", status.blocks_compaction()),
            (
                "needs_interrupt_before_park",
                status.needs_interrupt_before_park(),
            ),
            ("is_settled", status.is_settled()),
        ];
        for ((name, actual), expected) in predicates.into_iter().zip(expected) {
            assert_eq!(actual, expected, "{status:?}.{name}()");
        }
    }
}
