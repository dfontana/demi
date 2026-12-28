//! Pi queue text is a projection, not a command identifier. The journal
//! supplies requests/receipts; snapshots supply lane, position and removal
//! evidence. Keep those together so display, consumption and clear agree.

use std::collections::{HashMap, HashSet};

use demi_protocol::{
    acp::NoticeSeverity, delivery::owner_prompt_excerpt, event::QueuedMessage, meta::Origin,
};
use serde_json::Value;

use super::review::{self, Disposition, UserPrompt};
use super::{Decoded, PiCodec, wire};

const UNATTRIBUTED_CLEAR: &str =
    "Pi cleared its queue but did not identify every sender; check the session before resending";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Receipt {
    Pending,
    Started,
    Queued,
    Legacy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Unseen,
    // This id is attached to a snapshot row, even if the row was removed.
    Observed,
    // May have been transformed or may belong to an indistinguishable row.
    Uncertain,
    // Already observed at its exact text; only that text is now ambiguous.
    // Unlike an unresolved input it cannot explain a different new append.
    Displaced,
    // A matching removal and complete user event preceded the queue receipt.
    UserSeen,
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewScope {
    CurrentRun,
    NewOpeningOnly,
}

struct Prompt {
    text: Option<String>,
    origin: Option<Origin>,
    attachment_prompt_excerpt: Option<String>,
    topic: bool,
    follow_up: Option<bool>,
    receipt: Receipt,
    location: Location,
    /// Old queue rows remain useful to display/clear, not to review. An
    /// unseen preflight may survive settlement only as a new run opener.
    review: Option<ReviewScope>,
}

#[derive(Default)]
pub(super) struct UserEnd {
    pub attribution: Option<(Option<Origin>, Option<String>)>,
    pub review: Option<UserPrompt>,
}

#[derive(Debug, Clone)]
struct Row {
    text: String,
    source: Source,
    // Steering posted after Pi may have polled for follow-ups cannot
    // prove that the core consumed the same row the UI text-matched.
    before_poll: bool,
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    BetweenTurns,
    Opening,
    InTurn,
}

#[derive(Debug, Clone)]
enum Source {
    Native,
    Prompt(String),
    Uncertain,
}

type Lanes<T> = [Vec<T>; 2];

enum Removal {
    One(Row),
    Uncertain,
}

enum EmptySnapshot {
    Before {
        request_id: String,
        rows: Lanes<Row>,
    },
    Uncertain,
}

#[derive(Default)]
pub(super) struct PendingPrompts {
    prompts: HashMap<String, Prompt>,
    clearing: HashSet<String>,
    queue: Lanes<Row>,
    phase: Phase,
    // An empty snapshot before a clear reply is not itself a clear receipt.
    before_empty: Option<EmptySnapshot>,
    // A single removal can belong to the next user message. Latch the
    // decision at message_start when present, before other queue changes.
    removed: Option<Removal>,
    started: Option<(String, Option<String>)>,
    fenced: bool,
}

impl PendingPrompts {
    pub(super) fn awaiting_receipts(&self) -> bool {
        self.prompts.values().any(|p| p.receipt == Receipt::Pending)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.prompts.is_empty()
    }

    pub(super) fn input(&mut self, r: &Value, id: &str) {
        let meta = &r["_meta"]["demi"];
        let origin = serde_json::from_value(meta["origin"].clone()).ok();
        // This annotation comes from the input journal, not a Pi event. If
        // its value is malformed, never quote the projected body instead.
        let attachment_prompt_excerpt = (origin == Some(Origin::Human)
            && r.get("streamingBehavior").is_none()
            && meta.get("attachmentPromptExcerpt").is_some())
        .then(|| {
            meta["attachmentPromptExcerpt"]
                .as_str()
                .map(owner_prompt_excerpt)
                .filter(|excerpt| !excerpt.is_empty())
                .unwrap_or_else(|| "Attached files".into())
        });
        self.prompts.insert(
            id.into(),
            Prompt {
                text: r["message"].as_str().map(str::to_owned),
                origin,
                attachment_prompt_excerpt,
                // Even an untrusted topic annotation must not restore the
                // addressed prompt into General. Witnessing checks its type.
                topic: !r["_meta"]["demi"]["topicOrigin"].is_null()
                    || !r["_meta"]["demi"]["topicOriginV2"].is_null(),
                follow_up: match r["streamingBehavior"].as_str() {
                    Some("followUp") => Some(true),
                    // The older recorded RPC also uses `now` for steer.
                    Some(behavior) if !behavior.is_empty() => Some(false),
                    _ => None,
                },
                receipt: Receipt::Pending,
                location: Location::Unseen,
                review: (review::plain_prompt(r) && !self.fenced && !self.prompts.contains_key(id))
                    .then_some(ReviewScope::CurrentRun),
            },
        );
    }

    pub(super) fn is_pending_topic(&self, id: &str) -> bool {
        self.prompts
            .get(id)
            .is_some_and(|p| p.topic && p.receipt == Receipt::Pending)
    }

    pub(super) fn clear_input(&mut self, id: &str) {
        if self.clearing.is_empty() {
            self.before_empty = None;
        }
        self.clearing.insert(id.into());
    }

    /// Returns whether this answered a prompt's preflight.
    pub(super) fn receipt(&mut self, r: &Value, out: &mut Vec<Decoded>) -> bool {
        let (Some(id), Some(success)) = (r["id"].as_str(), r["success"].as_bool()) else {
            return false;
        };
        let Some(p) = self
            .prompts
            .get(id)
            .filter(|p| p.receipt == Receipt::Pending)
        else {
            return false;
        };
        let disposition = r["data"]["disposition"].as_str();
        if success
            && disposition == Some("queued")
            && let Some(lane) = p.follow_up
        {
            // This callback proves which RPC queued a row, not which
            // transformation produced the displayed text. A competing
            // callback invalidates the provisional match before any use.
            self.invalidate_other_appends(lane, Some(id));
        }
        let p = self.prompts.get_mut(id).unwrap();
        // The modern SDK emits the append before its queued disposition.
        // Tolerate other orders for the ordinary queue, not review proof.
        if disposition == Some("queued") && p.location == Location::Unseen {
            p.review = None;
        }
        if success
            && disposition == Some("queued")
            && p.location == Location::UserSeen
            && !self.fenced
        {
            out.push(Decoded::Consumed(id.into()));
        }
        if !success
            || disposition == Some("handled")
            || matches!(p.location, Location::Finished | Location::UserSeen)
        {
            self.prompts.remove(id);
        } else {
            p.receipt = match disposition {
                Some("queued") => Receipt::Queued,
                Some("started") => Receipt::Started,
                _ => Receipt::Legacy,
            };
            if p.receipt == Receipt::Queued
                && p.location == Location::Observed
                && p.origin.is_some()
                && !self.fenced
                && self
                    .queue
                    .iter()
                    .flatten()
                    .any(|r| matches!(&r.source, Source::Prompt(source) if source == id))
            {
                PiCodec::event(out, super::AgentEvent::Queue(self.preview()));
            }
        }
        true
    }

    fn invalidate_other_appends(&mut self, follow_up: bool, confirmed: Option<&str>) {
        for (id, p) in &mut self.prompts {
            if p.receipt == Receipt::Pending
                && matches!(p.location, Location::Observed | Location::UserSeen)
                && p.follow_up == Some(follow_up)
                && Some(id.as_str()) != confirmed
            {
                p.location = Location::Uncertain;
            }
        }
    }

    pub(super) fn fence(&mut self) {
        self.fenced = true;
        self.run_edge();
        self.invalidate_review();
    }

    pub(super) fn invalidate_review(&mut self) {
        for p in self.prompts.values_mut() {
            p.review = None;
        }
    }

    pub(super) fn confirm_empty(&mut self) {
        if self.clearing.is_empty() {
            // A correlated idle observation with an explicit empty queue
            // fences the lost prefix from a later independent prompt.
            *self = Self::default();
        }
    }

    pub(super) fn run_edge(&mut self) {
        self.removed = None;
        self.started = None;
    }

    pub(super) fn opening(&mut self) {
        self.phase = Phase::Opening;
    }

    pub(super) fn opening_user_for(&self, id: Option<&str>) -> bool {
        self.phase == Phase::Opening
            && id
                .is_some_and(|id| self.started.as_ref().and_then(|(_, p)| p.as_deref()) == Some(id))
    }

    pub(super) fn assistant_start(&mut self) {
        self.phase = Phase::InTurn;
    }

    pub(super) fn turn_end(&mut self) {
        self.run_edge();
        self.phase = Phase::BetweenTurns;
    }

    pub(super) fn settled(&mut self, clean_boundary: bool) {
        self.turn_end();
        // Pi defers prompt() received while emitting the previous
        // agent_settled hook until after the native settlement. An unseen
        // preflight can still prove a *new* opening by its own started
        // receipt and complete user pair. Never carry a queue observation,
        // started request, or ambiguous/cancelled identity to a new run.
        self.prompts.retain(|_, p| {
            p.review = (p.review == Some(ReviewScope::CurrentRun)
                && clean_boundary
                && p.receipt == Receipt::Pending
                && p.location == Location::Unseen)
                .then_some(ReviewScope::NewOpeningOnly);
            matches!(p.receipt, Receipt::Pending | Receipt::Queued)
        });
    }

    pub(super) fn snapshot(&mut self, r: &Value) -> (Vec<QueuedMessage>, bool) {
        let Some(texts) = parse_rows(r) else {
            self.fence();
            return (Vec::new(), true);
        };
        let previous = std::mem::take(&mut self.queue);
        let mut changed = false;
        let mut removed = Vec::new();
        let empty = texts.iter().all(Vec::is_empty);
        for (lane, (old, new)) in previous.iter().zip(texts).enumerate() {
            let follow_up = lane == 1;
            let rows = if new.is_empty() && !old.is_empty() {
                changed = true;
                removed.extend(old.iter().cloned());
                Vec::new()
            } else if new.len() >= old.len() && old.iter().zip(&new).all(|(o, n)| o.text == *n) {
                let mut rows = old.clone();
                rows.extend(self.new_rows(new.into_iter().skip(old.len()).collect(), follow_up));
                rows
            } else if let Some(i) = one_removed(old, &new) {
                changed = true;
                let mut rows = old.clone();
                removed.push(rows.remove(i));
                rows
            } else {
                // A mixed replacement or missing delta cannot transfer old
                // row identities to the new order.
                changed = true;
                removed.extend(old.iter().cloned().map(|row| Row {
                    source: Source::Uncertain,
                    ..row
                }));
                new.into_iter()
                    .map(|text| Row {
                        text,
                        before_poll: false,
                        source: Source::Uncertain,
                    })
                    .collect()
            };
            self.queue[lane] = rows;
        }
        let could_be_clear = empty && !self.clearing.is_empty();
        if changed {
            self.removed = Some(match removed.pop() {
                Some(row) if !could_be_clear && removed.is_empty() && self.removed.is_none() => {
                    self.removal(row, previous[0].len() > self.queue[0].len())
                }
                _ => Removal::Uncertain,
            });
            if could_be_clear {
                self.before_empty = Some(match (self.before_empty.as_ref(), self.clearing.len()) {
                    (None, 1) => EmptySnapshot::Before {
                        request_id: self.clearing.iter().next().unwrap().clone(),
                        rows: previous,
                    },
                    // Multiple requests or empty transitions could account
                    // for these rows; matching texts cannot disambiguate.
                    _ => EmptySnapshot::Uncertain,
                });
            }
        }
        (self.preview(), false)
    }

    fn removal(&mut self, row: Row, steering: bool) -> Removal {
        // Pi publishes the opening user before polling, even when the row
        // survived an earlier, aborted run. Later, its public projection
        // always removes equal steering text first; a late steer may instead
        // have displaced an already-drained follow-up.
        let late_collision = steering
            && !row.before_poll
            && self.queue[1].iter().any(|other| other.text == row.text);
        if self.phase != Phase::Opening && !late_collision {
            return Removal::One(row);
        }
        self.displace(&row.text);
        Removal::Uncertain
    }

    // An ambiguous message can displace another equal row on the next
    // poll. Keep the ambiguity local to this text, not the whole queue.
    fn displace(&mut self, text: &str) {
        for row in self.queue.iter_mut().flatten().filter(|r| r.text == text) {
            row.source = Source::Uncertain;
        }
        for p in self.prompts.values_mut() {
            if p.location == Location::Observed && p.text.as_deref() == Some(text) {
                p.location = Location::Displaced;
            }
        }
    }

    fn preview(&self) -> Vec<QueuedMessage> {
        self.queue
            .iter()
            .enumerate()
            .flat_map(|(lane, rows)| rows.iter().map(move |r| (lane, r)))
            .map(|(lane, row)| self.normalized(row, lane == 1))
            .collect()
    }

    fn new_rows(&mut self, texts: Vec<String>, follow_up: bool) -> Vec<Row> {
        if texts.is_empty() {
            return Vec::new();
        }
        // A new append cannot identify an older, still provisional
        // append in the same lane. A pending match becomes observable
        // only at its own queued receipt, never on text alone.
        self.invalidate_other_appends(follow_up, None);
        let possible = self.candidates(follow_up);
        // A custom harness that reports a queue append for an idle-only
        // prompt cannot prove that the row is ordinary, restorable input.
        let unexpected_scoped = self.prompts.values().any(|p| {
            (p.topic || p.attachment_prompt_excerpt.is_some())
                && p.follow_up.is_none()
                && matches!(p.receipt, Receipt::Pending | Receipt::Queued)
        });
        let source = if self.fenced || unexpected_scoped || texts.len() != 1 || possible.is_empty()
        {
            None
        } else {
            let mut matches = possible
                .iter()
                .filter(|id| self.prompts[*id].text.as_deref() == Some(&texts[0]));
            let exact = matches.next();
            exact
                .filter(|_| {
                    matches.next().is_none()
                        && possible.iter().all(|id| {
                            let p = &self.prompts[id];
                            p.location == Location::Unseen
                                && (possible.len() == 1 || p.receipt == Receipt::Pending)
                        })
                })
                .cloned()
        };
        let source = if let Some(id) = source {
            self.prompts.get_mut(&id).unwrap().location = Location::Observed;
            Source::Prompt(id)
        } else if self.fenced || unexpected_scoped || !possible.is_empty() {
            for id in possible {
                self.prompts.get_mut(&id).unwrap().location = Location::Uncertain;
            }
            Source::Uncertain
        } else {
            Source::Native
        };
        texts
            .into_iter()
            .map(|text| Row {
                text,
                before_poll: self.phase == Phase::InTurn,
                source: source.clone(),
            })
            .collect()
    }

    fn candidates(&self, follow_up: bool) -> Vec<String> {
        self.prompts
            .iter()
            .filter(|(_, p)| {
                p.follow_up == Some(follow_up)
                    && matches!(p.location, Location::Unseen | Location::Uncertain)
                    && matches!(p.receipt, Receipt::Pending | Receipt::Queued)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn normalized(&self, row: &Row, follow_up: bool) -> QueuedMessage {
        let origin = match &row.source {
            Source::Prompt(id) if !self.fenced => self.prompts.get(id).and_then(|p| {
                (p.receipt == Receipt::Queued
                    && matches!(p.location, Location::Observed | Location::Unseen))
                .then_some(p.origin)
                .flatten()
            }),
            _ => None,
        };
        QueuedMessage {
            text: row.text.clone(),
            follow_up,
            origin,
        }
    }

    pub(super) fn user_start(&mut self, text: String, out: &mut Vec<Decoded>) {
        let id = self.user_candidate(&text, out);
        self.started = Some((text, id));
    }

    pub(super) fn user_end(
        &mut self,
        text: &str,
        finalized: bool,
        out: &mut Vec<Decoded>,
    ) -> UserEnd {
        let opening = self.phase == Phase::Opening;
        if opening {
            self.phase = Phase::InTurn;
        }
        let had_start = self.started.is_some();
        let id = match self.started.take() {
            Some((started, id)) if started == text => id,
            Some(_) => None,
            None => self.user_candidate(text, out),
        };
        let Some((id, p)) = id.and_then(|id| self.prompts.get(&id).map(|p| (id, p))) else {
            return UserEnd::default();
        };
        if !matches!(p.location, Location::Unseen | Location::Observed) || self.fenced {
            return UserEnd::default();
        }
        let review = if finalized
            && had_start
            && p.review.is_some()
            && self.clearing.is_empty()
            && self.before_empty.is_none()
        {
            self.review_prompt(&id, p, opening, text)
        } else {
            None
        };
        let attribution = (p.origin, p.attachment_prompt_excerpt.clone());
        // The started/legacy response already accepted its prompt. For a
        // queued delivery require both halves of the evidence, in either
        // order. An early user event alone does not resolve preflight.
        if p.receipt == Receipt::Pending && p.location == Location::Observed {
            self.prompts.get_mut(&id).unwrap().location = Location::UserSeen;
            return UserEnd {
                attribution: None,
                review,
            };
        }
        if p.receipt == Receipt::Queued {
            out.push(Decoded::Consumed(id.clone()));
        }
        self.finish_prompt(&id);
        UserEnd {
            attribution: Some(attribution),
            review,
        }
    }

    fn review_prompt(&self, id: &str, p: &Prompt, opening: bool, text: &str) -> Option<UserPrompt> {
        let disposition = match (opening, p.location, p.receipt) {
            // A different unresolved preflight could have rewritten its
            // input to the same opening even if its submitted text differed.
            (true, Location::Unseen, Receipt::Started | Receipt::Pending)
                if self.prompts.iter().all(|(other, p)| {
                    other == id
                        || p.receipt == Receipt::Queued
                        || matches!(p.location, Location::Finished | Location::UserSeen)
                }) =>
            {
                Disposition::Started
            }
            // An observed row can only get here through an attributed
            // removal latched at user start. Equal remaining rows make
            // text-based removals insufficient for the stronger witness.
            (false, Location::Observed, Receipt::Queued | Receipt::Pending)
                if p.review == Some(ReviewScope::CurrentRun)
                    && self.queue.iter().flatten().all(|row| row.text != text) =>
            {
                Disposition::Queued
            }
            _ => return None,
        };
        Some(UserPrompt {
            id: id.to_owned(),
            disposition,
            awaiting_receipt: p.receipt == Receipt::Pending,
        })
    }

    fn user_candidate(&mut self, text: &str, out: &mut Vec<Decoded>) -> Option<String> {
        let removed = self.removed.take();
        if self.fenced || self.before_empty.is_some() {
            return None;
        }
        // Without the corresponding removal, an unchanged snapshot can
        // hide a later equal append from a different sender. Withdraw the
        // stale preview now, before a wake or clear can use that identity.
        if !matches!(&removed, Some(Removal::One(row)) if row.text == text)
            && self
                .queue
                .iter()
                .flatten()
                .any(|r| r.text == text && !matches!(r.source, Source::Uncertain))
        {
            self.displace(text);
            PiCodec::event(out, super::AgentEvent::Queue(self.preview()));
            return None;
        }
        if let Some(removal) = removed {
            return match removal {
                Removal::One(Row {
                    text: removed,
                    source: Source::Prompt(id),
                    ..
                }) if removed == text
                    && !self.prompts.iter().any(|(other, p)| {
                        other != &id
                            && p.text.as_deref() == Some(text)
                            && matches!(
                                p.location,
                                Location::Unseen | Location::Uncertain | Location::Displaced
                            )
                    }) =>
                {
                    Some(id)
                }
                _ => None,
            };
        }
        let mut exact = self.prompts.iter().filter(|(_, p)| {
            !matches!(p.location, Location::Finished | Location::UserSeen)
                && p.text.as_deref() == Some(text)
        });
        let (id, p) = exact.next()?;
        // A direct prompt has no queue row. A queued one must have
        // positive removal evidence above, even if its text is unique.
        (exact.next().is_none() && p.location == Location::Unseen && p.receipt != Receipt::Queued)
            .then(|| id.clone())
    }

    fn finish_prompt(&mut self, id: &str) {
        if let Some(p) = self.prompts.get_mut(id) {
            if p.receipt == Receipt::Pending {
                p.location = Location::Finished;
            } else {
                self.prompts.remove(id);
            }
        }
    }

    pub(super) fn clear_response(&mut self, r: &Value, out: &mut Vec<Decoded>) -> Option<Decoded> {
        let request_id = r["id"].as_str()?;
        if !self.clearing.remove(request_id) {
            return None;
        }
        let failed = |error: &str| Decoded::QueueClearFailed {
            request_id: request_id.into(),
            error: error.into(),
        };
        let succeeded = |cleared, warning| Decoded::QueueCleared {
            request_id: request_id.into(),
            cleared,
            warning,
        };
        let owns_snapshot = matches!(&self.before_empty,
            Some(EmptySnapshot::Before { request_id: owner, .. }) if owner == request_id);
        let still_clearing = !self.clearing.is_empty();
        let ambiguous = !owns_snapshot && (self.before_empty.is_some() || still_clearing);
        let before_empty = if !still_clearing || owns_snapshot {
            // Other replies cannot use or discard a snapshot reserved for
            // an earlier request. Once its owner replies, keep the fence
            // for remaining requests instead of falling back to literal text.
            let snapshot = self.before_empty.take();
            if still_clearing {
                self.before_empty = Some(EmptySnapshot::Uncertain);
            }
            match snapshot {
                Some(EmptySnapshot::Before { rows, .. }) if owns_snapshot => Some(rows),
                _ => None,
            }
        } else {
            None
        };
        let texts = if r["success"] == true {
            parse_rows(&r["data"])
        } else {
            None
        };
        let Some(texts) = texts else {
            let error = r["error"]
                .as_str()
                .unwrap_or("Pi did not confirm clearing its queue");
            return Some(failed(error));
        };
        if texts.iter().all(Vec::is_empty) {
            return Some(succeeded(Vec::new(), None));
        }
        self.removed = None;
        let expected = texts.iter().map(Vec::len).sum::<usize>();
        if ambiguous || self.fenced {
            if still_clearing && self.before_empty.is_none() {
                self.before_empty = Some(EmptySnapshot::Uncertain);
            }
            return Some(failed(UNATTRIBUTED_CLEAR));
        }
        let mut cleared = Vec::new();
        let mut scoped = 0;
        for (lane, texts) in texts.into_iter().enumerate() {
            let follow_up = lane == 1;
            let rows = before_empty
                .as_ref()
                .map_or(&self.queue[lane], |old| &old[lane]);
            let matched =
                rows.len() == texts.len() && rows.iter().zip(&texts).all(|(r, t)| r.text == *t);
            let rows = if matched {
                // A snapshot may have raced an unresolved enqueue receipt.
                // The clear's exact payload is the cancellation evidence.
                let rows = rows.clone();
                if before_empty.is_none() {
                    self.queue[lane].clear();
                }
                rows
            } else if rows.is_empty()
                && before_empty.is_none()
                && !self.possible_clear_candidate(follow_up)
            {
                // Legacy journals may omit snapshots. Only untracked native
                // text can be returned without enqueue evidence: a tracked
                // prompt might have been rewritten to any literal in its lane.
                texts
                    .into_iter()
                    .map(|text| Row {
                        text,
                        source: Source::Native,
                        before_poll: false,
                    })
                    .collect()
            } else {
                // Do not assign a different list to obsolete row positions.
                Vec::new()
            };
            for row in rows {
                match &row.source {
                    Source::Native => cleared.push(self.normalized(&row, follow_up)),
                    Source::Prompt(id)
                        if self.prompts.get(id).is_some_and(|p| {
                            matches!(p.location, Location::Observed | Location::Unseen)
                                && p.receipt == Receipt::Queued
                        }) =>
                    {
                        // The topic ledger owns this text and recipient. Never
                        // restore a scoped prompt into General's draft/queue.
                        if self.prompts.get(id).is_some_and(|p| p.topic) {
                            scoped += 1;
                        } else {
                            cleared.push(self.normalized(&row, follow_up));
                        }
                        self.finish_prompt(id);
                        out.push(Decoded::Cleared(id.clone()));
                    }
                    _ => {}
                }
            }
        }
        if cleared.is_empty() && scoped == 0 {
            return Some(failed(UNATTRIBUTED_CLEAR));
        }
        let warning = if cleared.len() + scoped != expected {
            PiCodec::notice(out, NoticeSeverity::Warning, UNATTRIBUTED_CLEAR, None);
            Some(UNATTRIBUTED_CLEAR.into())
        } else {
            None
        };
        Some(succeeded(cleared, warning))
    }

    fn possible_clear_candidate(&self, follow_up: bool) -> bool {
        self.prompts.values().any(|p| {
            p.follow_up.is_none_or(|mode| mode == follow_up)
                && p.receipt != Receipt::Started
                && !matches!(p.location, Location::Finished | Location::UserSeen)
        })
    }
}

fn parse_rows(r: &Value) -> Option<Lanes<String>> {
    let read = |key: &str| -> Option<Vec<String>> {
        r[key]
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    Some([read(wire::QUEUE_KEYS[0].0)?, read(wire::QUEUE_KEYS[1].0)?])
}

fn one_removed(old: &[Row], new: &[String]) -> Option<usize> {
    if old.len() != new.len() + 1 {
        return None;
    }
    // Pi removes the first occurrence of the text in a lane, not the last
    // member of a run of identical rows.
    (0..old.len()).find(|i| {
        !old[..*i].iter().any(|r| r.text == old[*i].text)
            && old
                .iter()
                .enumerate()
                .filter(|(j, _)| j != i)
                .zip(new)
                .all(|((_, o), n)| o.text == *n)
    })
}
