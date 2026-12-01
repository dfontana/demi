use super::natural_cmp;
use std::cmp::Ordering;

#[test]
fn natural_order_compares_numeric_runs_and_keeps_zero_equivalents_tied() {
    assert_eq!(natural_cmp("w9", "w10"), Ordering::Less);
    assert_eq!(natural_cmp("a02b", "a2c"), Ordering::Less);
    assert_eq!(natural_cmp("agent-0002", "agent-2"), Ordering::Equal);
    assert_eq!(natural_cmp("worker", "worker-0"), Ordering::Less);
}
