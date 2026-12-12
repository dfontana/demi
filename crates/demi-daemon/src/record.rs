//! Interpretation of one launch record, without live effects or replay policy.

use demi_adapters::driver::{Driver, Output};
use demi_protocol::event::{AgentEvent, TranscriptEntry};
use demi_protocol::ids::Cursor;

use crate::journal::{Dir, Record};

pub(crate) enum Decoded {
    Events(Vec<AgentEvent>),
    Stdout(Vec<Output>),
}

pub(crate) fn decode(driver: &mut dyn Driver, record: &Record) -> Decoded {
    let Record { dir, body, at, .. } = record;
    match *dir {
        Dir::In => Decoded::Events(driver.decode_input(body, *at)),
        Dir::Tick => Decoded::Events(driver.expire(*at)),
        Dir::Out => Decoded::Stdout(driver.decode(body, *at)),
        Dir::Oversized { bytes } => Decoded::Stdout(driver.decode_oversized(body, bytes, *at)),
    }
}

/// One output in raw decode order, before the display is cursor-indexed.
/// The actor observes display and sideband outputs; history uses only display.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Observed<'a> {
    Event(&'a AgentEvent),
    Hydrated(&'a mut Vec<TranscriptEntry>),
    Effect(Output),
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum Step {
    Hydrated(Vec<TranscriptEntry>),
    Event(AgentEvent),
}

impl Step {
    pub(crate) fn into_event(self) -> AgentEvent {
        match self {
            Self::Hydrated(_) => AgentEvent::Hydrated,
            Self::Event(event) => event,
        }
    }
}

/// Snapshots (one marker each) precede ordinary events in cursor order.
/// Receipts, settlement and other live effects never take a cursor slot.
#[derive(Default)]
pub(crate) struct Display {
    snapshots: Vec<Vec<TranscriptEntry>>,
    events: Vec<AgentEvent>,
}

impl Display {
    pub(crate) fn events(events: Vec<AgentEvent>) -> Self {
        Self {
            events,
            ..Self::default()
        }
    }

    pub(crate) fn observe(&mut self, output: Output) -> Observed<'_> {
        match output {
            Output::Event(event) => Observed::Event(self.events.push_mut(event)),
            Output::Hydrated(Ok(entries)) => Observed::Hydrated(self.snapshots.push_mut(entries)),
            effect => Observed::Effect(effect),
        }
    }

    pub(crate) fn iter_events(&self) -> impl Iterator<Item = &AgentEvent> {
        self.snapshots
            .iter()
            .map(|_| &AgentEvent::Hydrated)
            .chain(&self.events)
    }

    pub(crate) fn steps(self) -> impl Iterator<Item = Step> {
        self.snapshots
            .into_iter()
            .map(Step::Hydrated)
            .chain(self.events.into_iter().map(Step::Event))
    }
}

/// A record starts at index 0. Closing events at the last record's position
/// start after its last event, or at 0 if that record emitted nothing.
pub(crate) fn indexed<T>(
    launch: u32,
    seq: u64,
    after: Option<Cursor>,
    steps: impl IntoIterator<Item = T>,
) -> impl Iterator<Item = (Cursor, T)> {
    let start = after
        .filter(|c| c.launch == launch && c.seq == seq)
        .map_or(0, |c| c.idx + 1);
    steps.into_iter().enumerate().map(move |(i, step)| {
        (
            Cursor {
                launch,
                seq,
                idx: start + i as u32,
            },
            step,
        )
    })
}
