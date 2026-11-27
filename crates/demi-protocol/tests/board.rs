use demi_protocol::board::*;
use demi_protocol::daemon::method;
use demi_protocol::ids::{AgentId, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fmt::Debug;

fn round_trip<T>(wire: Value) -> T
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let value: T = serde_json::from_value(wire.clone()).expect("decodes");
    assert_eq!(serde_json::to_value(&value).unwrap(), wire);
    value
}

fn agent() -> BoardAgent {
    BoardAgent {
        id: AgentId::from("01JAGENT"),
        name: "worker".into(),
    }
}

#[test]
fn board_ids_and_draft_discriminants_are_exact() {
    let root = round_trip::<BoardDraft>(json!({
        "kind": "root",
        "topic": "contract",
        "title": "API shape",
        "body": "The field is optional."
    }));
    assert_eq!(
        root,
        BoardDraft::Root {
            topic: BoardTopic::Contract,
            title: "API shape".into(),
            body: "The field is optional.".into(),
            mention_ids: vec![],
        }
    );
    let reply = round_trip::<BoardDraft>(json!({
        "kind":"reply", "threadId":"01JTHREAD", "body":"Clarification", "mentionIds":["01JOTHER"]
    }));
    assert_eq!(
        reply,
        BoardDraft::Reply {
            thread_id: ThreadId::from("01JTHREAD"),
            body: "Clarification".into(),
            mention_ids: vec![AgentId::from("01JOTHER")],
        }
    );
    assert_eq!(
        serde_json::to_value(ThreadId::from("01JTHREAD")).unwrap(),
        json!("01JTHREAD")
    );
    assert_eq!(
        serde_json::to_value(PostId::from("01JPOST")).unwrap(),
        json!("01JPOST")
    );
    assert_eq!(
        serde_json::to_value(BoardTopic::Handoff).unwrap(),
        json!("handoff")
    );

    assert!(serde_json::from_value::<BoardDraft>(json!({"kind":"nested"})).is_err());
    assert!(
        serde_json::from_value::<BoardDraft>(json!({
            "kind":"root", "topic":"status", "title":"x", "body":"y"
        }))
        .is_err()
    );
}

#[test]
fn paging_params_are_flat_and_parent_scoped() {
    let params = round_trip::<BoardThreadsParams>(json!({
        "parentId":"01JPARENT", "after":"cursor", "limit":50
    }));
    assert_eq!(params.parent_id, AgentId::from("01JPARENT"));
    assert_eq!(params.after.as_deref(), Some("cursor"));
    assert_eq!(params.limit, Some(50));

    let empty_page: BoardThreadsParams = serde_json::from_value(json!({
        "parentId":"01JPARENT"
    }))
    .unwrap();
    assert_eq!((empty_page.after, empty_page.limit), (None, None));
    assert!(
        serde_json::from_value::<BoardThreadsParams>(json!({
            "parentId":"01JPARENT", "page":{"limit":10}
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<BoardThreadsParams>(json!({
            "parentId":"01JPARENT", "after":"cursor", "author":"x"
        }))
        .is_err()
    );

    let thread = round_trip::<BoardThreadParams>(json!({
        "parentId":"01JPARENT", "threadId":"01JTHREAD", "after":"reply-cursor", "limit":1
    }));
    assert_eq!(thread.parent_id, AgentId::from("01JPARENT"));
    assert_eq!(thread.thread_id, ThreadId::from("01JTHREAD"));
    assert_eq!(thread.limit, Some(1));
}

#[test]
fn post_inputs_reject_author_origin_and_unknown_fields() {
    let post = json!({
        "parentId":"01JPARENT", "clientKey":"retry_1", "draft":{
            "kind":"root", "topic":"question", "title":"Question", "body":"Details"
        }
    });
    let decoded = round_trip::<BoardPostParams>(post.clone());
    assert_eq!(decoded.parent_id, AgentId::from("01JPARENT"));
    assert_eq!(decoded.client_key, "retry_1");
    assert!(
        serde_json::from_value::<BoardPostParams>({
            let mut value = post.clone();
            value["author"] = json!({"id":"forged"});
            value
        })
        .is_err()
    );
    assert!(
        serde_json::from_value::<BoardPostParams>({
            let mut value = post.clone();
            value["origin"] = json!("owner");
            value
        })
        .is_err()
    );
    assert!(
        serde_json::from_value::<BoardPostParams>(json!({
            "parentId":"01JPARENT", "clientKey":"retry_1", "draft":{
                "kind":"root", "topic":"question", "title":"Question", "body":"Details",
                "author":{"id":"forged"}
            }
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<BoardThreadParams>(json!({
            "parentId":"01JPARENT", "threadId":"01JTHREAD", "origin":"owner"
        }))
        .is_err()
    );
}

#[test]
fn numeric_wire_types_reject_negative_and_overflow_values() {
    assert!(
        serde_json::from_str::<BoardThreadParams>(
            r#"{
        "parentId":"01JPARENT", "threadId":"01JTHREAD", "limit":-1
    }"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<BoardThreadParams>(
            r#"{
        "parentId":"01JPARENT", "threadId":"01JTHREAD", "limit":4294967296
    }"#
        )
        .is_err()
    );
}

#[test]
fn nullable_page_key_and_thread_root_shape_are_exact() {
    let page = BoardPage::<BoardPost> {
        items: vec![],
        next: None,
    };
    assert_eq!(serde_json::to_value(page).unwrap()["next"], Value::Null);

    let wire = json!({
        "parentId": "01JPARENT", "threadId": "01JTHREAD", "topic": "question", "title": "Question",
        "createdAt": 10, "updatedAt": 12, "replyCount": 1
    });
    let thread = round_trip::<BoardThreadSummary>(wire.clone());
    let root = BoardPost {
        post_id: PostId::from("01JROOT"),
        author: agent(),
        body: "Root body".into(),
        mentions: vec![],
        created_at: Timestamp(10),
    };
    let detail = BoardThreadPage {
        thread,
        root,
        replies: BoardPage {
            items: vec![],
            next: None,
        },
    };
    let detail_wire = serde_json::to_value(detail).unwrap();
    assert_eq!(detail_wire["thread"], wire);
    let mut fields = wire;
    fields.as_object_mut().unwrap().remove("parentId");
    assert!(serde_json::from_value::<BoardThreadSummary>(fields.clone()).is_err());
    round_trip::<RepoThreadSummary>(fields);
    assert_eq!(detail_wire["root"]["postId"], "01JROOT");
    assert!(
        detail_wire["replies"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(detail_wire["replies"]["next"], Value::Null);
}

#[test]
fn post_receipt_uses_parent_id_and_no_team_id() {
    let receipt = BoardPostReceipt {
        parent_id: AgentId::from("01JPARENT"),
        thread_id: ThreadId::from("01JTHREAD"),
        post_id: PostId::from("01JPOST"),
    };
    let wire = serde_json::to_value(receipt).unwrap();
    assert_eq!(
        wire,
        json!({"parentId":"01JPARENT", "threadId":"01JTHREAD", "postId":"01JPOST"})
    );
}

#[cfg(feature = "codegen")]
#[test]
fn catalogue_and_generated_bridge_surface_match_rescope() {
    use demi_protocol::schema::{self, BRIDGE_METHODS};
    use demi_protocol::ts;

    let board_methods = [
        method::BOARDS_THREADS,
        method::BOARDS_THREAD,
        method::BOARDS_POST,
        method::BOARDS_REPOS,
        method::BOARDS_REPO_THREADS,
        method::BOARDS_REPO_THREAD,
        method::BOARDS_REPO_POST,
    ];
    assert!(
        board_methods
            .into_iter()
            .all(|entry| method::ALL.contains(&entry))
    );
    assert_eq!(
        board_methods
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        method::ALL
            .iter()
            .filter(|entry| entry.starts_with("boards."))
            .copied()
            .collect()
    );
    assert!(
        board_methods
            .into_iter()
            .all(|entry| BRIDGE_METHODS.contains(&entry))
    );
    assert_eq!(
        board_methods
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        BRIDGE_METHODS
            .iter()
            .filter(|entry| entry.starts_with("boards."))
            .copied()
            .collect()
    );

    let value = schema::value();
    let methods = value["x-daemon-methods"].as_object().unwrap();
    for entry in board_methods {
        assert!(methods.contains_key(entry), "missing bridge method {entry}");
    }
    let thread_properties = &value["$defs"]["BoardThreadSummary"]["properties"];
    assert!(thread_properties.get("parentId").is_some());
    assert!(thread_properties.get("attention").is_none());
    let params = &value["$defs"]["BoardThreadsParams"]["properties"];
    for field in ["parentId", "after", "limit"] {
        assert!(params.get(field).is_some(), "missing {field}");
    }
    assert_eq!(params["limit"]["minimum"], 1);
    assert_eq!(params["limit"]["maximum"], 50);
    let draft_variants = value["$defs"]["BoardDraft"]["oneOf"].as_array().unwrap();
    let reply = draft_variants
        .iter()
        .find(|variant| variant["properties"]["kind"]["const"] == "reply")
        .expect("reply variant");
    for field in ["threadId", "mentionIds"] {
        assert!(reply["properties"].get(field).is_some(), "missing {field}");
    }
    assert_eq!(reply["additionalProperties"], false);

    let page_ref = methods[method::BOARDS_THREADS]["result"]["$ref"]
        .as_str()
        .expect("paged result uses a generated type reference");
    let page_name = page_ref.strip_prefix("#/$defs/").unwrap();
    let page = &value["$defs"][page_name];
    assert!(page["properties"]["items"].is_object());
    assert!(page["properties"]["next"].is_object());

    let generated = ts::typescript();
    for constant in [
        "BOARDS_THREADS: \"boards.threads\"",
        "BOARDS_THREAD: \"boards.thread\"",
        "BOARDS_POST: \"boards.post\"",
    ] {
        assert!(
            generated.contains(constant),
            "missing TS constant {constant}"
        );
    }
    assert!(!generated.contains("BOARDS_LIST"));
    assert!(!generated.contains("BOARDS_MANAGE"));
    assert!(generated.contains("threadId: ThreadId"));
    assert!(generated.contains("mentionIds?: AgentId[]"));
}
