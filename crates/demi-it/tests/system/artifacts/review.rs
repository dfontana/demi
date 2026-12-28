//! Exercise revision admission, then publish from the exact live scripted tool window.

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};

use crate::common::{Client, PiGate, World, pi_text_exchange, wait};

use super::publication;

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

pub(crate) fn owner_client(world: &World) -> Client {
    let mut client = Client::connect(&world.runtime().join("demid.sock"));
    let hello = client.ok(
        "hello",
        json!({"client":"tui","protocolVersion":PROTOCOL_VERSION}),
    );
    assert!(
        hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("artifacts.revision.v1"))
    );
    client
}

#[derive(Debug, PartialEq)]
pub(crate) struct RevisionTarget {
    pub(crate) publication: Value,
    target: Value,
    conversation_generation: u64,
    authority: Option<Value>,
}

pub(crate) fn revision_target(owner: &mut Client, id: &str, key: &str) -> RevisionTarget {
    let rows = owner.ok("artifacts.list", json!({"creator":id}));
    let receipt = rows["receipts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == key)
        .unwrap();
    assert!(receipt["publication"].is_object());
    let row = owner.row(id);
    let is_director = row["role"] == "director";
    let conversation_generation = row["conversation"]["generation"].as_u64().unwrap_or(0);
    let authority = row["projectAuthority"]
        .as_object()
        .map(|a| json!({"leadId": a["leadId"], "revision": a["revision"]}));
    let mut lineage = vec![id.to_owned()];
    let mut current = row;
    while let Some(parent) = current["parentId"].as_str() {
        lineage.push(parent.to_owned());
        current = owner.row(parent);
    }
    let publication = receipt["publication"].clone();
    let target = json!({"creator":id,"key":key,"publication":publication,"scope":id,
        "scope_kind":if is_director {"general"} else {"subtree"},"lineage":lineage});
    RevisionTarget {
        publication,
        target,
        conversation_generation,
        authority,
    }
}

impl RevisionTarget {
    pub(crate) fn params(&self, request: &str) -> Value {
        let mut params = json!({"target":self.target,"request":request,"conversation_generation":self.conversation_generation});
        if let Some(authority) = &self.authority {
            params["authority"] = authority.clone();
        }
        params
    }
}

pub(crate) fn request_revision(
    owner: &mut Client,
    target: &RevisionTarget,
    request: &str,
) -> Value {
    owner.ok("artifacts.requestRevision", target.params(request))
}

pub(crate) fn owner_input(key: &str, edition: u64, request: &str) -> String {
    format!("Revision requested for {key}, edition {edition}.\n{request}")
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
    id: &str,
    key: &str,
    title: &str,
    files: &[&str],
) -> Value {
    let mut owner = owner_client(world);
    let target = revision_target(&mut owner, id, key);
    let request = format!("Please revise the artifact to show {title}.");
    let edition = target.publication["edition"].as_u64().unwrap();
    let role = owner.row(id)["role"].as_str().unwrap().to_owned();
    let scripted = ScriptedRevision::expect(
        world,
        &role,
        &owner_input(key, edition, &request),
        &format!("Updated {title}."),
    );
    assert_eq!(request_revision(&mut owner, &target, &request), "accepted");
    scripted.start(world, &mut owner, id);
    let result = world
        .agent_client(id)
        .ok("artifacts.publish", scripted.params(key, title, files));
    scripted.finish();
    owner.idle(id);
    result
}
