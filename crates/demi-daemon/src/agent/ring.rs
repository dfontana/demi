use std::collections::VecDeque;

use demi_protocol::event::EventEnvelope;
use demi_protocol::ids::Cursor;

/// Published events kept in memory per agent for `events.subscribe{since}`.
const RING: usize = 10_000;

/// The agent's latest published events: every one after `from` is here.
#[derive(Default)]
pub struct Ring {
    from: Option<Cursor>,
    pub(super) events: VecDeque<EventEnvelope>,
}

impl Ring {
    pub(super) fn starting_after(from: Option<Cursor>) -> Ring {
        Ring {
            from,
            events: VecDeque::new(),
        }
    }

    pub(super) fn push(&mut self, e: EventEnvelope) {
        if self.events.len() == RING
            && let Some(old) = self.events.pop_front()
        {
            self.from = Some(old.cursor);
        }
        self.events.push_back(e);
    }

    /// Events after `c`, or `None` when the ring doesn't reach back that
    /// far (the subscriber then replays from the logs).
    pub fn after(&self, c: Cursor) -> Option<Vec<EventEnvelope>> {
        self.from.filter(|from| c >= *from)?;
        Some(
            self.events
                .iter()
                .filter(|e| e.cursor > c)
                .cloned()
                .collect(),
        )
    }
}

#[cfg(test)]
mod ring_tests {
    use super::*;
    use demi_protocol::event::AgentEvent;
    use demi_protocol::ids::Timestamp;

    fn cursor(seq: u64) -> Cursor {
        Cursor {
            launch: 1,
            seq,
            idx: 0,
        }
    }

    #[test]
    fn an_evicted_cursor_requires_log_replay_but_the_boundary_is_covered() {
        let mut ring = Ring::starting_after(Some(cursor(0)));
        for seq in 1..=RING as u64 + 2 {
            ring.push(EventEnvelope {
                agent_id: "a".into(),
                cursor: cursor(seq),
                at: Timestamp(seq),
                event: AgentEvent::Raw(serde_json::Value::Null),
            });
        }
        assert!(ring.after(cursor(1)).is_none(), "never silently truncate");
        let events = ring.after(cursor(2)).unwrap();
        assert_eq!(events.len(), RING);
        assert_eq!(events[0].cursor, cursor(3));
        assert!(ring.after(cursor(RING as u64 + 2)).unwrap().is_empty());
        assert!(Ring::default().after(cursor(0)).is_none());
    }
}
