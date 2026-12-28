//! Normalize Pi records for the daemon. Keep the raw codec API available for
//! recorded fixture replay, without a second object owning launch state.

use demi_protocol::acp::{Notice, NoticeSeverity, SessionUpdate};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::Origin;

use crate::command::HarnessCommand;
use crate::driver::{Driver, EncodedCommand, Idle, Output, ReviewWitness};
use crate::pi::{RECORD_CAP_LABEL, harness::control_response, hydrate_entries, wire};

use super::{Decoded, PiCodec};

impl Driver for PiCodec {
    fn encode(&mut self, cmd: &HarnessCommand) -> Result<EncodedCommand, String> {
        self.encode_with_responses(cmd).map_err(|e| e.to_string())
    }

    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Output> {
        let mut out = Vec::new();
        for d in PiCodec::decode(self, line, at) {
            match d {
                Decoded::Event(e) => out.push(Output::Event(e)),
                Decoded::TopicReply(witness) => out.push(Output::TopicReply(witness)),
                Decoded::Review(witness) => out.push(Output::Review(witness)),
                Decoded::Settled(s) => out.push(Output::Settled(s)),
                Decoded::TurnEnded => out.push(Output::TurnEnded),
                // A queued prompt is accepted only once Pi consumes it.
                Decoded::Consumed(id) => out.push(Output::Accepted { id, result: Ok(()) }),
                Decoded::Cleared(id) => out.push(Output::Accepted {
                    id,
                    result: Err("removed from Pi's queue before it ran".into()),
                }),
                Decoded::QueueClearFailed { request_id, error } => {
                    out.push(Output::QueueClearFailed { request_id, error })
                }
                Decoded::QueueCleared {
                    request_id,
                    cleared,
                    warning,
                } => {
                    // Demi's own pushes go back to their pending deliveries,
                    // not to the owner.
                    let (mut owner, mut others) = (Vec::new(), Vec::new());
                    for m in cleared {
                        match m.origin {
                            Some(Origin::Demi) => {}
                            Some(Origin::Human) | None => owner.push(m.text),
                            Some(Origin::Agent | Origin::Director | Origin::Harness) => {
                                others.push(m)
                            }
                        }
                    }
                    out.push(Output::QueueCleared {
                        request_id,
                        owner,
                        others,
                        warning,
                    });
                }
                Decoded::Response(r) if r.command == wire::PROMPT => {
                    if let Some(receipt) = r.topic_prompt.clone() {
                        out.push(Output::Control {
                            request_id: r.id.clone().expect("known topic command has an id"),
                            result: Ok(crate::driver::ControlResponse::TopicPrompt(receipt)),
                        });
                    } else {
                        out.extend(control_response(&r));
                    }
                    // `queued` is not consumption: an interrupt's clear_queue,
                    // a kill or a forced attach can still drop it. Its receipt
                    // is `Consumed` (or `Cleared`/exit as a refusal).
                    let queued = r.success && r.data["disposition"] == "queued";
                    if let Some(id) = r.id
                        && !queued
                    {
                        out.push(Output::Accepted {
                            id,
                            result: if r.success {
                                Ok(())
                            } else {
                                Err(r.error.unwrap_or_else(|| "prompt refused".into()))
                            },
                        });
                    }
                }
                Decoded::Response(r) if r.command == wire::GET_STATE => {
                    out.push(Output::Probed);
                    out.extend(control_response(&r));
                }
                Decoded::Response(r) if r.command == wire::GET_ENTRIES => {
                    let Some(since) = self.hydrating.take() else {
                        continue;
                    };
                    out.push(Output::Hydrated(if r.success {
                        hydrate_entries(
                            self.agent_id.clone(),
                            &self.cwd,
                            &r.data,
                            since.as_deref(),
                            at,
                        )
                    } else {
                        Err(r.error.unwrap_or_else(|| "get_entries refused".into()))
                    }));
                }
                // Its texts arrived as `QueueCleared`.
                Decoded::Response(r) if r.command == wire::CLEAR_QUEUE => {}
                Decoded::Response(r) => {
                    out.extend(control_response(&r));
                }
            }
        }
        out
    }

    fn decode_oversized(&mut self, head: &[u8], bytes: u64, at: Timestamp) -> Vec<Output> {
        // A whole session can outgrow the cap: fail the hydration with its
        // real reason, once, instead of the generic warning.
        if self.hydrating.is_some() && contains(head, br#""command":"get_entries""#) {
            self.hydrating = None;
            self.invalidate_review_input();
            let mut out: Vec<Output> = PiCodec::expire(self, at)
                .into_iter()
                .map(Output::Event)
                .collect();
            self.review.take_boundary();
            let reason = format!(
                "response {:.1} MB exceeds the {RECORD_CAP_LABEL} record cap",
                bytes as f64 / 1e6
            );
            let notice = Notice::new(
                NoticeSeverity::Warning,
                "couldn't load Pi's session after attach",
            )
            .description(Some(format!(
                "{reason}; the agent continues, see Pi's session file"
            )));
            out.push(Output::Event(AgentEvent::Update(SessionUpdate::Notice(
                notice,
            ))));
            out.push(Output::Review(ReviewWitness::Boundary));
            out.push(Output::Hydrated(Err(format!(
                "couldn't load Pi's session after attach: {reason}"
            ))));
            return out;
        }
        PiCodec::decode_oversized(self, head, bytes, at)
            .into_iter()
            .filter_map(|d| match d {
                Decoded::Event(e) => Some(Output::Event(e)),
                Decoded::Review(witness) => Some(Output::Review(witness)),
                _ => None,
            })
            .collect()
    }

    fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent> {
        PiCodec::decode_input(self, line, at)
    }

    fn take_review_boundary(&mut self) -> bool {
        self.review.take_boundary()
    }

    fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent> {
        PiCodec::expire(self, now)
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        PiCodec::next_deadline(self)
    }

    fn history_gap(&mut self) {
        PiCodec::history_gap(self);
    }

    fn finish(&mut self) -> Vec<AgentEvent> {
        PiCodec::finish(self)
    }

    fn set_rate_limit_patterns(&mut self, patterns: &[String]) {
        PiCodec::set_rate_limit_patterns(self, patterns);
    }

    fn is_busy(&self) -> bool {
        PiCodec::is_busy(self)
    }

    fn is_compacting(&self) -> bool {
        self.compacting
    }

    fn run_generation(&self) -> u64 {
        self.run_generation
    }

    fn project_mcp_digest(&self) -> Option<&str> {
        PiCodec::project_mcp_digest(self)
    }

    fn has_open_requests(&self) -> bool {
        !self.dialogs.is_empty()
    }

    /// Pi handles RPC commands concurrently: `get_state` can read idle during
    /// prompt input or auth preflight. Idle is confirmed only by a sample
    /// requested after every prompt's own receipt.
    fn idle(&self) -> Idle {
        if self.idle_confirmed() && !self.is_busy() {
            Idle::Confirmed
        } else if self.pending_prompts.awaiting_receipts() {
            Idle::AwaitingReceipts
        } else {
            Idle::Unconfirmed
        }
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}
