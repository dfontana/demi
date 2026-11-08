use demi_protocol::daemon::{Empty, Notification, method, notification};
use demi_protocol::workspace::ForgetWorkspaceResult;
use serde_json::json;
use std::collections::BTreeSet;

#[test]
fn catalogue_keeps_all_35_protocol_4_wire_names() {
    let expected = [
        "hello",
        "tui.presence",
        "daemon.status",
        "daemon.shutdown",
        "director.ensure",
        "director.new",
        "agents.list",
        "agents.get",
        "agents.spawn",
        "agents.send",
        "agents.result",
        "agents.wait",
        "agents.commands",
        "agents.compact",
        "agents.configure",
        "agents.models",
        "agents.control",
        "agents.interrupt",
        "agents.dequeue",
        "agents.stop",
        "agents.remove",
        "agents.resume",
        "workspaces.diff",
        "workspaces.forget",
        "attach.begin",
        "attach.end",
        "attach.release",
        "attach.status",
        "transcript.get",
        "events.subscribe",
        "requests.list",
        "requests.respond",
        "requests.ack",
        "deliveries.ack",
        "mcp.catalog",
    ];
    assert_eq!(method::ALL, expected);
    assert_eq!(
        method::ALL.len(),
        method::ALL.iter().collect::<BTreeSet<_>>().len()
    );
    assert_eq!(demi_protocol::PROTOCOL_VERSION, 4);
}

#[test]
fn empty_and_forget_reply_keep_object_and_null_shapes() {
    assert_eq!(serde_json::to_value(Empty {}).unwrap(), json!({}));
    let reply = ForgetWorkspaceResult {
        path: "/tmp/workspace".into(),
        directory_deleted: false,
        kept_edits: None,
        cache_warning: None,
    };
    assert_eq!(
        serde_json::to_value(reply).unwrap(),
        json!({
            "path": "/tmp/workspace", "directoryDeleted": false, "keptEdits": null, "cacheWarning": null,
        })
    );
    assert_eq!(
        serde_json::to_value(Notification::Lagged).unwrap(),
        json!({"method": notification::LAGGED})
    );
}

#[cfg(feature = "codegen")]
#[test]
fn catalogue_covers_connection_and_normal_server_handlers() {
    let schema = demi_protocol::schema::value();
    let methods = schema["x-daemon-methods"].as_object().unwrap();
    let declared: BTreeSet<_> = methods
        .values()
        .map(|m| m["constant"].as_str().unwrap())
        .collect();
    let server = include_str!("../../demi-daemon/src/server.rs");
    let served: BTreeSet<_> = server
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("rpc_method::")?
                .split_once(" =>")
                .map(|(constant, _)| constant)
        })
        .collect();
    assert_eq!(
        declared, served,
        "every served method, including connection handlers, belongs in the catalogue"
    );
    assert!(
        server
            .lines()
            .all(|line| !(line.trim().starts_with('"') && line.contains(" =>"))),
        "do not add unregistered literal method arms"
    );
    assert_eq!(
        methods.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        method::ALL.iter().copied().collect()
    );
}

#[cfg(feature = "codegen")]
#[test]
fn shared_reader_contract_is_not_serialization_exact() {
    let reader = demi_protocol::schema::value();
    let required = reader["$defs"]["ForgetWorkspaceResult"]["required"]
        .as_array()
        .unwrap();
    let writer = schemars::generate::SchemaSettings::default()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<ForgetWorkspaceResult>();
    let writer_required = writer.as_value()["required"].as_array().unwrap();
    for key in ["keptEdits", "cacheWarning"] {
        assert!(
            !required.contains(&json!(key)),
            "the reader accepts omission"
        );
        assert!(
            writer_required.contains(&json!(key)),
            "the writer always emits null or a value"
        );
    }
}

#[cfg(feature = "codegen")]
#[test]
fn generated_contract_keeps_nonobvious_success_shapes_and_constants() {
    let schema = demi_protocol::schema::value();
    let methods = &schema["x-daemon-methods"];
    assert_eq!(
        methods[method::AGENTS_SEND]["result"],
        json!({"$ref":"#/$defs/Disposition"})
    );
    assert_eq!(
        methods[method::TRANSCRIPT_GET]["result"],
        json!({"$ref":"#/$defs/TranscriptPage"})
    );
    for (wire, ty) in [
        (method::ATTACH_STATUS, "AttachStatus"),
        (method::AGENTS_RESULT, "AgentResult"),
    ] {
        assert_eq!(
            methods[wire]["result"],
            json!({"anyOf":[{"$ref":format!("#/$defs/{ty}")},{"type":"null"}]})
        );
    }
    for wire in [method::ATTACH_END, method::ATTACH_RELEASE] {
        assert_eq!(
            methods[wire]["result"],
            json!({"$ref":"#/$defs/AttachStatus"})
        );
    }
    let pushed: BTreeSet<_> = schema["$defs"]["Notification"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| branch["properties"]["method"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(pushed, notification::ALL.iter().copied().collect());
    let ts = demi_protocol::ts::typescript();
    assert!(ts.contains("export const MAX_WAIT_MS = 120000;"));
    assert!(ts.contains("export const RESULT_TEXT_CAP = 16384;"));
    assert!(ts.contains("export interface Empty { [key: string]: never }"));
}
