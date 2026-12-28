//! Exercise revision admission, then publish from the exact live scripted tool window.

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};

use crate::common::{Client, PiGate, World, pi_text_exchange, wait};

use super::{Shelf, publication};

const MARKER: &str = "demi.artifact_execution.v1";

pub(in crate::artifacts) fn transcript_has(
    owner: &mut Client,
    id: &str,
    kind: &str,
    text: &str,
) -> bool {
    owner.transcript(id)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| {
            entry["update"]["sessionUpdate"] == kind && entry["update"]["content"]["text"] == text
        })
}

pub(crate) fn tui_client(world: &World) -> (Client, Value) {
    let mut client = Client::connect(&world.runtime().join("demid.sock"));
    let hello = client.ok(
        "hello",
        json!({"client":"tui","protocolVersion":PROTOCOL_VERSION}),
    );
    (client, hello)
}

/// Capture the edition from the read-only TUI catalog. Publishing and normal
/// CLI reads expose the stable URL but deliberately omit this pinned tuple.
pub(crate) fn edition_receipt(catalog: &mut Client, receipt: &Value) -> Value {
    let list = catalog.ok("artifacts.list", json!({"creator":receipt["creator"]}));
    let current = list["receipts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == receipt["key"])
        .expect("catalog receipt");
    let mut unpinned = current.clone();
    assert!(
        unpinned
            .as_object_mut()
            .unwrap()
            .remove("publication")
            .is_some()
    );
    assert_eq!(&unpinned, receipt, "capture the exact committed receipt");
    current.clone()
}

/// An explicit browser revision request anchored to a full selection of the
/// first node in the *published* entry, not text already changed in staging.
pub(crate) struct RevisionRequest<'a> {
    receipt: &'a Value,
    edition: u64,
    notes: Value,
}

impl<'a> RevisionRequest<'a> {
    pub(crate) fn on_first_node(receipt: &'a Value, quote: &str, request: &str) -> Self {
        let edition = receipt["publication"]["edition"].as_u64().unwrap();
        let page = receipt["entry"].as_str().unwrap();
        let notes = json!({"notes":[{
            "number":1, "request":request,
            "anchor":{"page":page,"edition":edition.to_string(),"node":1,
                "kind":"selection","label":"Selection in first block","quote":quote,
                "source":"rendered","context":quote,"start":0,"end":quote.encode_utf16().count()}
        }]});
        Self {
            receipt,
            edition,
            notes,
        }
    }

    pub(crate) fn input(&self) -> String {
        browser_input(
            self.receipt["key"].as_str().unwrap(),
            self.edition,
            &self.notes,
        )
    }

    pub(crate) fn post(&self, shelf: &Shelf, status: u16) -> Vec<u8> {
        let path = shelf.path(self.receipt["url"].as_str().unwrap());
        let endpoint = format!("{}{}", path.replacen("/r/", "/feedback/", 1), self.edition);
        let mut payload = self.notes.clone();
        payload["revision"] = json!(true);
        shelf.post_json(&endpoint, status, &payload)
    }

    pub(crate) fn submit(&self, shelf: &Shelf) -> Value {
        let response: Value = serde_json::from_slice(&self.post(shelf, 200)).unwrap();
        assert_eq!(response["status"], "accepted");
        assert!(response["receipt"].as_str().is_some_and(|s| !s.is_empty()));
        response
    }
}

pub(crate) fn browser_input(key: &str, edition: u64, payload: &Value) -> String {
    format!(
        "Review comments for {key}, edition {edition}.\nRevision requested for this edition.\n{payload}"
    )
}

pub(crate) fn execution_marker(kind: &str, id: &str) -> Value {
    json!({"record":{"type":"extension_ui_request","id":format!("{id}-{kind}"),"method":"setStatus",
        "statusKey":MARKER,"statusText":json!({"kind":kind,"id":id}).to_string()}})
}

/// The raw marker must be journaled by the current live actor. An ensuing
/// actor-backed transcript read crosses its record-processing boundary;
/// reading the fake's side of a pipe or sleeping would not prove that.
pub(crate) fn wait_execution(world: &World, owner: &mut Client, id: &str, execution: &str) {
    let journal = world.agent_dir(id);
    let latest = || {
        journal
            .read_dir()
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let launch = name
                    .to_str()?
                    .strip_prefix("events.")?
                    .strip_suffix(".log")?
                    .parse::<u32>()
                    .ok()?;
                Some((launch, entry.path()))
            })
            .max_by_key(|(launch, _)| *launch)
            .map(|(_, path)| path)
    };
    assert!(
        wait(|| latest()
            .and_then(|path| fs::read_to_string(path).ok())
            .is_some_and(|records| {
                records
                    .lines()
                    .any(|line| line.contains(MARKER) && line.contains(execution))
            })),
        "private execution marker not journaled in the current launch"
    );
    let transcript = owner.transcript(id);
    assert!(
        !transcript.to_string().contains(execution),
        "execution marker leaked into transcript"
    );
    assert!(
        !owner.row(id)["extensionStatus"]
            .to_string()
            .contains(execution),
        "private marker leaked into the owner roster"
    );
}

pub(crate) fn execution_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "ca11f1ee-ffee-4000-8000-{:012x}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

pub(crate) fn exchange(input: &str, answer: &str, streaming: &str) -> Value {
    let mut exchange = pi_text_exchange(input, answer);
    exchange["expect"]["streamingBehavior"] = json!(streaming);
    let emit = exchange["emit"].as_array_mut().unwrap();
    let user = emit[2]["record"]["message"].clone();
    emit.insert(2, json!({"record":{"type":"message_start","message":user}}));
    exchange
}

pub(crate) struct ScriptedRevision {
    pub(crate) execution: String,
    before: PiGate,
    open: PiGate,
    input: String,
}

impl ScriptedRevision {
    /// Leave the scripted Pi tool active around a real authenticated bridge RPC.
    /// Gate 1 witnesses consumption without any execution marker. Gate 2 keeps
    /// the call open until the bridge RPC has completed. Both barriers also
    /// require an observed event in the live actor, not just a fake Pi write.
    pub(crate) fn expect(world: &World, role: &str, input: &str, answer: &str) -> Self {
        let before = world.pi_gate("review user finalized, execution not yet started");
        let open = world.pi_gate("review execution active");
        let execution = execution_id();
        let mut step = exchange(input, answer, "followUp");
        let emit = step["emit"].as_array_mut().unwrap();
        emit.splice(4..4, [
            json!({"wait":before.path()}),
            json!({"record":{"type":"tool_execution_start","toolName":"artifact_publish","toolCallId":"fixture-publish","args":{}}}),
            execution_marker("start", &execution),
            json!({"wait":open.path()}),
            execution_marker("end", &execution),
            json!({"record":{"type":"tool_execution_end","toolName":"artifact_publish","toolCallId":"fixture-publish","isError":false,"result":{}}}),
        ]);
        world.expect_case(role, vec![step]);
        Self {
            execution,
            before,
            open,
            input: input.into(),
        }
    }

    pub(crate) fn wait_consumed(&self, owner: &mut Client, id: &str) {
        assert!(
            wait(|| transcript_has(owner, id, "user_message_chunk", &self.input)),
            "exact review input must be consumed before tool execution"
        );
    }

    pub(crate) fn start(&self, world: &World, owner: &mut Client, id: &str) {
        self.wait_consumed(owner, id);
        self.before.wait_for_peer().release();
        wait_execution(world, owner, id, &self.execution);
    }

    pub(crate) fn params(&self, key: &str, title: &str, files: &[&str]) -> Value {
        let mut params = publication(key, title, files);
        params["execution"] = json!(self.execution);
        params
    }

    pub(crate) fn finish(self) {
        self.open.release();
    }
}

pub(crate) fn request_and_revise(
    world: &World,
    shelf: &Shelf,
    receipt: &Value,
    quote: &str,
    title: &str,
    files: &[&str],
) -> Value {
    let id = receipt["creator"].as_str().unwrap();
    let key = receipt["key"].as_str().unwrap();
    let mut owner = world.client();
    let current = edition_receipt(&mut tui_client(world).0, receipt);
    let request = RevisionRequest::on_first_node(
        &current,
        quote,
        &format!("Please revise the artifact to show {title}."),
    );
    let role = owner.row(id)["role"].as_str().unwrap().to_owned();
    let scripted =
        ScriptedRevision::expect(world, &role, &request.input(), &format!("Updated {title}."));
    request.submit(shelf);
    scripted.start(world, &mut owner, id);
    let result = world
        .agent_client(id)
        .ok("artifacts.publish", scripted.params(key, title, files));
    scripted.finish();
    owner.idle(id);
    result
}
