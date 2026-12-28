use super::*;
use crate::client::socket_test_dir;
use demi_protocol::PROTOCOL_VERSION;
use demi_tui::Host;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::time::Duration;

#[test]
fn pre_dispatch_rejection_is_known_but_generic_daemon_refusal_is_not() {
    let text = "identical error text";
    assert_eq!(
        operation_error(CallError::rpc(RpcError::INVALID_PARAMS, text)),
        OperationError::NotAttempted(text.into()),
    );
    assert_eq!(
        operation_error(CallError::rpc(RpcError::REFUSED, text)),
        OperationError::Unconfirmed(text.into()),
    );
    assert_eq!(
        operation_error(CallError::message(text)),
        OperationError::Unconfirmed(text.into()),
    );
}

#[test]
fn handoff_transport_keeps_exact_target_and_never_replays_an_unconfirmed_mutation() {
    use demi_tui::ReceiptTransport;

    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let wire = json!({"authority":{"leadId":"Atlas", "directorId":"root", "handler":"owner", "revision":3},"deliveryId":"result", "turn":7});
    let target: HandoffTarget = serde_json::from_value(wire.clone()).unwrap();
    let peer = std::thread::spawn(move || {
        for attempt in 0..5 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut read = || {
                let mut frame = String::new();
                assert!(reader.read_line(&mut frame).unwrap() > 0);
                serde_json::from_str::<Value>(&frame).unwrap()
            };
            let hello = read();
            assert_eq!(hello["method"], method::HELLO);
            let caps = if attempt == 0 {
                vec![]
            } else {
                vec![AUTHORITY_CAPABILITY]
            };
            writeln!(stream, "{}", json!({"jsonrpc":"2.0", "id":hello["id"], "result":{
                "daemonVersion":"fixture", "protocolVersion":PROTOCOL_VERSION, "capabilities":caps
            }})).unwrap();
            if attempt != 0 {
                let request = read();
                let mut reply = json!({"jsonrpc":"2.0", "id":request["id"]});
                if attempt <= 2 {
                    assert_eq!(request["method"], method::PROJECT_REPLY_HANDOFF);
                    assert_eq!(
                        request["params"],
                        json!({"target":wire,"text":format!("reply {attempt}")})
                    );
                    if attempt == 1 {
                        continue;
                    } // Lost after submission.
                    reply["result"] = json!("queued");
                } else {
                    assert_eq!(request["method"], method::PROJECT_DISMISS_HANDOFF);
                    assert_eq!(request["params"], wire);
                    // Missing result is not the expected explicit JSON null.
                    if attempt == 4 {
                        reply["result"] = Value::Null;
                    }
                }
                writeln!(stream, "{reply}").unwrap();
            }
            assert_eq!(reader.read_line(&mut String::new()).unwrap(), 0);
        }
    });
    let host = TuiReceiptTransport(paths);
    let reply = |n| {
        host.reply_handoff(HandoffReplyParams {
            target: target.clone(),
            text: format!("reply {n}"),
        })
    };
    assert!(matches!(reply(0), Err(OperationError::NotAttempted(_))));
    assert!(matches!(reply(1), Err(OperationError::Unconfirmed(_))));
    assert_eq!(reply(2), Ok(Disposition::Queued));
    assert!(matches!(
        host.dismiss_handoff(target.clone()),
        Err(OperationError::Unconfirmed(_))
    ));
    host.dismiss_handoff(target).unwrap();
    peer.join().unwrap();
}

#[test]
fn artifact_unpublish_never_falls_back_or_retries_after_lost_reply() {
    use demi_protocol::artifact::{ArtifactPublication, ArtifactUnpublishScope};

    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer = std::thread::spawn(move || {
        for supports in [false, true] {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut frame = String::new();
            assert!(reader.read_line(&mut frame).unwrap() > 0);
            let hello: Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(hello["method"], method::HELLO);
            let mut capabilities = vec!["artifacts.v1"];
            if supports {
                capabilities.push(ARTIFACT_UNPUBLISH_CAPABILITY);
            }
            writeln!(socket, "{}", json!({"jsonrpc":"2.0", "id": hello["id"], "result": {
                "daemonVersion":"fixture", "protocolVersion":PROTOCOL_VERSION, "capabilities": capabilities
            }})).unwrap();
            frame.clear();
            let len = reader.read_line(&mut frame).unwrap();
            if supports {
                assert!(len > 0);
                let request: Value = serde_json::from_str(&frame).unwrap();
                assert_eq!(request["method"], method::ARTIFACTS_UNPUBLISH);
                assert_eq!(
                    request["params"],
                    json!({
                        "creator":"worker", "scope":"lead", "scope_kind":"subtree", "key":"review",
                    "lineage":["worker", "lead", "root"],
                        "publication":{"instance":"edition-instance", "edition":3}
                    })
                );
                // A disconnect supplies no proof of removal or refusal.
            } else {
                assert_eq!(len, 0, "no legacy fallback RPC");
            }
        }
        listener.set_nonblocking(true).unwrap();
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    });
    let params = ArtifactUnpublishParams {
        creator: "worker".into(),
        key: "review".into(),
        scope: "lead".into(),
        scope_kind: ArtifactUnpublishScope::Subtree,
        lineage: ["worker", "lead", "root"]
            .into_iter()
            .map(AgentId::from)
            .collect(),
        publication: ArtifactPublication {
            instance: "edition-instance".into(),
            edition: 3,
        },
    };
    let mut host = TuiHost::new(paths);
    assert!(matches!(
        host.artifact_unpublish(params.clone()),
        Err(OperationError::NotAttempted(_))
    ));
    assert!(matches!(
        host.artifact_unpublish(params),
        Err(OperationError::Unconfirmed(_))
    ));
    peer.join().unwrap();
}

#[test]
fn project_repository_transport_never_downgrades_a_bound_create() {
    use demi_tui::ReceiptTransport;

    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer = std::thread::spawn(move || {
        for (advertised, expected) in [
            (false, None), // a bound operation cannot be downgraded
            (false, None), // chat files alone cannot support project files
            (false, Some(false)),
            (true, Some(true)),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let hello: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(hello["method"], "hello");
            let mut capabilities = vec![
                AUTHORITY_CAPABILITY,
                LIGHTWEIGHT_PROJECTS_CAPABILITY,
                demi_protocol::attachment::CAPABILITY,
                "attachments.generation.fixture",
            ];
            if advertised {
                capabilities.push(PROJECT_REPOSITORY_CAPABILITY);
            }
            writeln!(stream, "{}", json!({"jsonrpc":"2.0", "id":hello["id"], "result":{
                "daemonVersion":"fixture", "protocolVersion":PROTOCOL_VERSION, "capabilities":capabilities
            }})).unwrap();
            line.clear();
            let length = reader.read_line(&mut line).unwrap();
            let Some(bound) = expected else {
                assert_eq!(
                    length, 0,
                    "must not send an unbound replacement request: {line}"
                );
                continue;
            };
            assert!(length > 0);
            let create: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(create["method"], method::PROJECT_CREATE);
            let mut params = json!({"directorId":"root", "operationId":"op", "text":"Discuss it"});
            if bound {
                params["repository"] = json!("/outside/repo with spaces");
            }
            assert_eq!(create["params"], params);
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0", "id":create["id"], "result":{
                    "directorId":"root", "leadId":"lead", "operationId":"op", "name":"Discuss it"
                }})
            )
            .unwrap();
        }
    });
    let transport = TuiReceiptTransport(paths);
    let bound = ProjectCreateParams {
        files: None,
        director_id: "root".into(),
        operation_id: "op".into(),
        text: "Discuss it".into(),
        model: None,
        thinking: None,
        repository: Some("/outside/repo with spaces".into()),
        mcp: None,
    };
    assert!(matches!(
        transport.project_create(bound.clone()),
        Err(OperationError::NotAttempted(reason)) if reason.contains("newer daemon")
    ));
    let unbound = ProjectCreateParams {
        repository: None,
        ..bound.clone()
    };
    let with_files = ProjectCreateParams {
        files: Some(demi_protocol::attachment::ProjectAttachments {
            draft: AttachmentDraft {
                id: unbound.director_id.clone(),
                draft_id: "local".into(),
                cache_generation: "fixture".into(),
                authority: None,
            },
            attachments: vec!["file".into()],
        }),
        ..unbound.clone()
    };
    assert!(matches!(
        transport.project_create(with_files),
        Err(OperationError::NotAttempted(reason)) if reason.contains("files in New project")
    ));
    assert_eq!(transport.project_create(unbound).unwrap().lead_id.0, "lead");
    assert_eq!(transport.project_create(bound).unwrap().lead_id.0, "lead");
    peer.join().unwrap();
}

#[test]
fn project_mcp_checks_the_actual_connection_and_preserves_explicit_empty() {
    use demi_protocol::project::{ProjectMcpCatalogParams, ProjectMcpSelection};
    use demi_tui::{DeskRead, DeskReadResult, ReceiptTransport};

    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let digest = "f".repeat(64);
    let expected_digest = digest.clone();
    let peer = std::thread::spawn(move || {
        for (advertised, method) in [
            (false, None),
            (false, None),
            (true, Some(method::PROJECT_MCP_CATALOG)),
            (true, Some(method::PROJECT_CREATE)),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let hello: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(hello["method"], method::HELLO);
            let mut capabilities = vec![
                AUTHORITY_CAPABILITY,
                LIGHTWEIGHT_PROJECTS_CAPABILITY,
                PROJECT_LAUNCH_OPTIONS_CAPABILITY,
            ];
            if advertised {
                capabilities.push(PROJECT_MCP_CAPABILITY);
            }
            writeln!(stream, "{}", json!({"jsonrpc":"2.0", "id":hello["id"], "result":{
                "daemonVersion":"fixture", "protocolVersion":PROTOCOL_VERSION, "capabilities":capabilities
            }})).unwrap();
            line.clear();
            let len = reader.read_line(&mut line).unwrap();
            let Some(method) = method else {
                assert_eq!(len, 0, "no shadow catalog or unbound fallback: {line}");
                continue;
            };
            assert!(len > 0);
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            let result = if method == method::PROJECT_MCP_CATALOG {
                assert_eq!(
                    request["params"],
                    json!({"directorId":"root", "repository":"/fixture/repo"})
                );
                json!({"default":{"kind":"inherit"}, "servers":[], "globalSha256":expected_digest})
            } else {
                assert_eq!(
                    request["params"],
                    json!({
                        "directorId":"root", "operationId":"exact", "text":"Discuss it",
                        "mcp":{"globalSha256":expected_digest, "servers":[]}
                    })
                );
                json!({"directorId":"root", "leadId":"lead", "operationId":"exact", "name":"Discuss it"})
            };
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0", "id":request["id"], "result":result})
            )
            .unwrap();
        }
    });
    let request = DeskRead::ProjectMcpCatalog {
        params: ProjectMcpCatalogParams {
            director_id: "root".into(),
            repository: Some("/fixture/repo".into()),
        },
        visit: 2,
        generation: 7,
    };
    assert!(
        TuiHost::new(paths.clone())
            .desk_read(request.clone())
            .is_err()
    );
    let transport = TuiReceiptTransport(paths.clone());
    let params = ProjectCreateParams {
        director_id: "root".into(),
        operation_id: "exact".into(),
        text: "Discuss it".into(),
        model: None,
        thinking: None,
        repository: None,
        files: None,
        mcp: Some(ProjectMcpSelection {
            global_sha256: Some(digest.clone()),
            servers: vec![],
        }),
    };
    assert!(
        matches!(transport.project_create(params.clone()), Err(OperationError::NotAttempted(reason)) if reason.contains("MCP choices"))
    );
    assert!(
        matches!(TuiHost::new(paths).desk_read(request), Ok(DeskReadResult::ProjectMcpCatalog(result)) if result.global_sha256 == Some(digest))
    );
    assert_eq!(transport.project_create(params).unwrap().lead_id.0, "lead");
    peer.join().unwrap();
}

#[test]
fn invalid_foreground_attach_preserves_the_confirmed_handback() {
    use demi_tui::ActionJob;

    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for (method, result) in [
            (
                "hello",
                json!({"daemonVersion":"fixture","protocolVersion":PROTOCOL_VERSION,"capabilities":[]}),
            ),
            (method::ATTACH_BEGIN, json!({"leaseId":"L-1"})),
            (
                method::ATTACH_END,
                json!({
                    "leaseId":"L-1","state":"completed","zmxSession":"session","startedAt":1
                }),
            ),
        ] {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            if method == method::ATTACH_END {
                assert_eq!(request["params"]["leaseId"], "L-1");
            }
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0","id":request["id"],"result":result})
            )
            .unwrap();
        }
        assert_eq!(reader.read_line(&mut String::new()).unwrap(), 0);
    });
    let result = crate::attach::TuiAttach::new(paths, AgentId("target".into())).prepare();
    peer.join().unwrap();
    let Ok(demi_tui::PreparedAction::Done(demi_tui::ActionOutput::Attach {
        state: demi_protocol::attach::LeaseState::Completed,
        command_failed: true,
        detail,
    })) = result
    else {
        panic!("lost the confirmed handback");
    };
    assert!(detail.contains("invalid attach.begin response"), "{detail}");
}

#[test]
fn chat_writes_keep_admission_evidence_and_never_replay_a_lost_reply() {
    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer =
        std::thread::spawn(move || {
            for attempt in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut read = || {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    serde_json::from_str::<Value>(&line).unwrap()
                };
                let hello = read();
                assert_eq!(hello["method"], "hello");
                let caps = if attempt == 0 {
                    vec![]
                } else {
                    vec![chat::CAPABILITY]
                };
                writeln!(stream, "{}", json!({"jsonrpc":"2.0","id":hello["id"],"result":{
                "daemonVersion":"fixture","protocolVersion":PROTOCOL_VERSION,"capabilities":caps
            }})).unwrap();
                if attempt > 0 {
                    let request = read();
                    assert_eq!(request["method"], method::CHAT_SET_PRESENTATION);
                    // Every attempt is an explicit call with a new target, not
                    // an implicit retry of the previous write on reconnect.
                    assert_eq!(request["params"]["id"], format!("chat-{attempt}"));
                    let error = json!({"code":RpcError::REFUSED,"message":"same error"});
                    let mut reply = json!({"jsonrpc":"2.0","id":request["id"]});
                    match attempt {
                        1..=3 => {
                            reply["error"] = error;
                            if attempt == 1 {
                                reply["error"]["noEffect"] = json!("not_attempted");
                            }
                            if attempt == 2 {
                                reply["error"]["noEffect"] = json!("refused");
                            }
                        }
                        4 => continue, // lost reply after receiving the write
                        5 => reply["result"] = json!("not an acknowledgment"),
                        _ => reply["result"] = json!({}),
                    };
                    writeln!(stream, "{reply}").unwrap();
                }
                assert_eq!(reader.read_line(&mut String::new()).unwrap(), 0);
            }
        });
    let mut host = TuiHost::new(paths);
    let mut write = |n| {
        host.set_chat_presentation(SetChatPresentationParams {
            id: AgentId(format!("chat-{n}")),
            all_activity: true,
        })
    };
    use OperationError::*;
    assert!(matches!(write(0), Err(NotAttempted(_))));
    assert_eq!(write(1), Err(NotAttempted("same error".into())));
    assert_eq!(write(2), Err(Refused("same error".into())));
    assert_eq!(write(3), Err(Unconfirmed("same error".into())));
    assert!(matches!(write(4), Err(Unconfirmed(_))));
    assert!(matches!(write(5), Err(Unconfirmed(_))));
    write(6).unwrap();
    drop(host);
    peer.join().unwrap();
}

#[test]
fn fresh_tui_keeps_remembered_panel_unavailable_instead_of_running_stock_compact() {
    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for (method, result) in [
            (
                "hello",
                json!({"daemonVersion":"fixture","protocolVersion":PROTOCOL_VERSION,"capabilities":["panel.v1"]}),
            ),
            (
                "agents.commands",
                json!([{"name":"compact","source":"builtin","action":"compact"}]),
            ),
            (
                "panel.call",
                json!({"kind":"catalog","routes":[{"invocation":"compact","route":null}]}),
            ),
        ] {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0","id":request["id"],"result":result})
            )
            .unwrap();
        }
        assert_eq!(
            reader.read_line(&mut String::new()).unwrap(),
            0,
            "no stock compact or panel open was sent"
        );
    });
    let mut host = TuiHost::new(paths);
    let id = AgentId::from("AAA");
    let commands = host.commands(&id).unwrap();
    assert_eq!(
        commands[0].action,
        demi_protocol::control::CommandAction::NativePanel
    );
    assert_eq!(
        host.open_panel(&id, "compact").unwrap(),
        PanelReply::Refused {
            reason: demi_protocol::panel::PanelRefusal::Unavailable
        }
    );
    drop(host);
    peer.join().unwrap();
}

#[test]
fn board_reads_require_the_advertised_capability_and_use_the_selected_parent_scope() {
    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let hello: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(hello["method"], "hello");
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc":"2.0", "id":hello["id"], "result":{
                "daemonVersion":"fixture", "protocolVersion":PROTOCOL_VERSION,
                "capabilities":["boards.v1"]
            }})
        )
        .unwrap();

        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], "boards.threads");
        assert_eq!(request["params"], json!({"parentId":"AAA"}));
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc":"2.0", "id":request["id"], "result":{
                "items":[{"parentId":"AAA", "threadId":"T1", "topic":"contract",
                    "title":"schema", "createdAt":1, "updatedAt":2, "replyCount":0}],
                "next":null
            }})
        )
        .unwrap();
    });
    let mut host = TuiHost::new(paths);
    let result = host
        .board_read(demi_tui::BoardRead::Threads(
            demi_protocol::board::BoardThreadsParams {
                parent_id: AgentId::from("AAA"),
                after: None,
                limit: None,
            },
        ))
        .unwrap();
    assert!(matches!(
        result,
        demi_tui::BoardReadResult::Threads(page)
            if page.items.first().is_some_and(|item| item.summary.title == "schema")
    ));
    drop(host);
    peer.join().unwrap();
}

#[test]
fn old_daemon_boards_capability_is_not_an_empty_board() {
    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let hello: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(hello["method"], "hello");
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc":"2.0", "id":hello["id"], "result":{
                "daemonVersion":"old", "protocolVersion":PROTOCOL_VERSION
            }})
        )
        .unwrap();
        line.clear();
        assert_eq!(reader.read_line(&mut line).unwrap(), 0);
    });
    let mut host = TuiHost::new(paths);
    let error = host
        .board_read(demi_tui::BoardRead::Threads(
            demi_protocol::board::BoardThreadsParams {
                parent_id: AgentId::from("AAA"),
                after: None,
                limit: None,
            },
        ))
        .unwrap_err();
    assert!(error.contains("Boards unavailable"));
    drop(host);
    peer.join().unwrap();
}

#[test]
fn typed_host_reconnects_without_sending_selection_or_replaying_a_refusal() {
    let tmp = socket_test_dir();
    let paths = Paths {
        runtime: tmp.path().join("rt"),
        state: tmp.path().join("state"),
        data: tmp.path().join("data"),
        cache: tmp.path().join("cache"),
    };
    std::fs::create_dir(&paths.runtime).unwrap();
    let listener = UnixListener::bind(paths.socket()).unwrap();
    let peer = std::thread::spawn(move || {
        for attempt in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            for method in ["hello", "agents.configure"] {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], method);
                let mut response = json!({"jsonrpc":"2.0", "id":request["id"]});
                response["result"] = match method {
                    "hello" => {
                        assert_eq!(request["params"]["client"], "terminal_tui");
                        assert!(request["params"].get("desktopEnvironment").is_none());
                        assert!(request["params"].get("agentId").is_none());
                        json!({"daemonVersion":"fixture", "protocolVersion":PROTOCOL_VERSION})
                    }
                    "agents.configure" => {
                        assert_eq!(
                            request["params"],
                            json!({"id":"AAA", "thinking":"low", "conversationGeneration":0})
                        );
                        json!({"model":"fake/fake-2", "thinking":"low"})
                    }
                    _ => unreachable!(),
                };
                if attempt == 0 && method == "agents.configure" {
                    response.as_object_mut().unwrap().remove("result");
                    response["error"] = json!({"code":1,"message":"refused"});
                }
                writeln!(stream, "{response}").unwrap();
            }
            // The first failed operation must not replay on this connection.
            let mut line = String::new();
            assert_eq!(reader.read_line(&mut line).unwrap(), 0);
        }
    });
    let mut host = TuiHost::new(paths);
    assert_eq!(
        host.configure(&AgentId::from("AAA"), None, Some("low".into()), Some(0))
            .unwrap_err(),
        OperationError::Unconfirmed("refused".into())
    );
    assert!(host.client.is_none());
    let result = host
        .configure(&AgentId::from("AAA"), None, Some("low".into()), Some(0))
        .unwrap();
    assert_eq!(result.thinking.as_deref(), Some("low"));
    assert_eq!(result.model.as_deref(), Some("fake/fake-2"));
    drop(host);
    peer.join().unwrap();
}
