//! Synthetic Pi 1.10 threshold compaction within one outer run.
use super::*;

fn threshold_start() -> Value {
    json!({"type":"compaction_start","reason":"threshold"})
}

fn threshold_end() -> Value {
    json!({"type":"compaction_end","reason":"threshold","aborted":false,"willRetry":false,
        "result":{"summary":"Earlier work","firstKeptEntryId":"abc12345","tokensBefore":118000,
        "estimatedTokensAfter":24000,"usage":{},"details":{"readFiles":[],"modifiedFiles":[]}}})
}

fn wait_marker(c: &mut PiCodec, result: &Value) {
    let text = result["content"][0]["text"].as_str().unwrap();
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    out(
        c,
        set_status(
            "demi.project_wait.v1",
            json!({
                "toolCallId":result["toolCallId"], "sha256":digest,
                "projectResult":{"rootId":"lead","leadId":"child"}
            }),
        ),
    );
}

#[test]
fn threshold_during_idle_preflight_requires_an_exclusive_opening() {
    for case in [
        "control",
        "threshold",
        "open",
        "second prompt",
        "wrong receipt",
        "wrong user",
        "duplicate",
    ] {
        let mut c = ready();
        let child = ProjectResultProvenance {
            root_id: "lead".into(),
            lead_id: "child".into(),
        };
        let id = submit(
            &mut c,
            &HarnessCommand::DeliverProjectResult {
                text: PROMPT.into(),
                provenance: child.clone(),
            },
        );
        if case != "control" {
            out(&mut c, threshold_start());
            if case == "second prompt" {
                input(&mut c, PROMPT);
            }
            if case != "open" {
                out(&mut c, threshold_end());
            }
            if case == "duplicate" {
                out(&mut c, threshold_start());
                out(&mut c, threshold_end());
            }
        }
        let id = if case == "wrong receipt" {
            "other"
        } else {
            &id
        };
        let prompt = if case == "wrong user" {
            "Different input"
        } else {
            PROMPT
        };
        let (user, opening) = begin_with_events(&mut c, 1, "started", id, prompt);
        let meta = opening
            .iter()
            .find_map(|event| match event {
                Decoded::Event(AgentEvent::Update(SessionUpdate::UserMessageChunk(chunk))) => {
                    Some(DemiMeta::read(chunk.meta.as_ref()))
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(
            meta.project_result,
            (case == "control").then_some(child),
            "{case}"
        );
        let reply = stream(&mut c, 2, "stop", &[FINISHED]);
        manifest(&mut c, &[user, reply], false);
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let events = out(&mut c, json!({"type":"agent_settled","aborted":false}));
        let linked = events.iter().any(|r| {
            matches!(r,
                Decoded::Event(AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk)))
                    if DemiMeta::read(chunk.meta.as_ref()).project_reply_to.is_some()
            )
        });
        assert_eq!(linked, case == "control", "{case}");
        let expected = matches!(case, "control" | "threshold");
        assert!(
            events.iter().any(|r| matches!(r,
                Decoded::Settled(s) if s.text == FINISHED && s.report.is_some() == expected
            )),
            "{case}"
        );
    }
}

#[test]
fn only_an_intact_threshold_pair_can_bridge_tool_turns() {
    for case in [
        "valid",
        "no start",
        "no end",
        "nested",
        "duplicate end",
        "manual",
        "overflow",
        "mismatched start",
        "mismatched end",
        "mixed start",
        "aborted",
        "failed",
        "error with result",
        "retry",
        "missing retry",
        "missing abort",
        "empty result",
        "blank summary",
        "bad id",
        "bad tokens",
        "unknown result",
        "retry during",
        "injected message",
        "foreign prompt",
        "missing tool turn_end result",
        "changed tool turn_end",
        "missing turn_start",
        "duplicate turn_start",
        "changed manifest",
        "changed terminal",
        "unverified wait",
        "missing wait end",
        "bad digest",
        "stale authority",
        "late input",
    ] {
        let mut c = ready();
        let user = opening(&mut c, 1, "started");
        let turn = start_tool(&mut c, 1, "wait");
        wait_marker(&mut c, &turn[1]);
        if case == "unverified wait" {
            wait_marker(&mut c, &turn[1]);
        }
        end_tool(&mut c, &turn, case);
        let mut start = threshold_start();
        let mut end = threshold_end();
        match case {
            "manual" | "overflow" => {
                start["reason"] = json!(case);
                end["reason"] = json!(case);
            }
            "mismatched start" => start["reason"] = json!("overflow"),
            "mismatched end" => end["reason"] = json!("overflow"),
            "mixed start" => start["message"] = json!("unexpected"),
            "aborted" => end["aborted"] = json!(true),
            "failed" => {
                end.as_object_mut().unwrap().remove("result");
                end["errorMessage"] = json!("Auto-compaction failed");
            }
            "error with result" => end["errorMessage"] = json!("failure"),
            "retry" => end["willRetry"] = json!(true),
            "missing retry" => {
                end.as_object_mut().unwrap().remove("willRetry");
            }
            "missing abort" => {
                end.as_object_mut().unwrap().remove("aborted");
            }
            "empty result" => end["result"] = json!({}),
            "blank summary" => end["result"]["summary"] = json!(" "),
            "bad id" => end["result"]["firstKeptEntryId"] = Value::Null,
            "bad tokens" => end["result"]["tokensBefore"] = json!(-1),
            "unknown result" => end["result"]["extra"] = json!(true),
            _ => {}
        }
        if case != "no start" {
            out(&mut c, start);
        }
        match case {
            "nested" => {
                out(&mut c, threshold_start());
            }
            "retry during" => {
                out(&mut c, json!({"type":"auto_retry_start"}));
            }
            "injected message" => {
                out(
                    &mut c,
                    json!({"type":"entry_appended","entry":{
                "type":"custom_message","display":false,"content":"context"}}),
                );
            }
            "foreign prompt" => {
                input(&mut c, PROMPT);
            }
            _ => {}
        }
        if case != "no end" {
            out(&mut c, end);
        }
        if case == "duplicate end" {
            out(&mut c, threshold_end());
        }
        if case != "missing turn_start" {
            out(&mut c, json!({"type":"turn_start"}));
        }
        if case == "duplicate turn_start" {
            out(&mut c, json!({"type":"turn_start"}));
        }
        let [tool, mut result] = turn;
        let mut assistant = stream(&mut c, 10, "stop", &[FINISHED]);
        if case == "changed manifest" {
            result["content"][0]["text"] = json!("substituted");
        }
        if case == "changed terminal" {
            assistant["content"][0]["thinking"] = json!("substituted");
        }
        manifest(&mut c, &[user, tool, result, assistant], false);
        let mut marker = report_body(1, FINISHED);
        if case == "bad digest" {
            marker = report_body(1, "Earlier answer");
        }
        if case == "stale authority" {
            marker["authority"]["leadId"] = json!("other");
        }
        report(&mut c, marker);
        if case == "late input" {
            input(&mut c, PROMPT);
        }
        origin(&mut c, "settled", 1);
        let s = settle(&mut c, Some(false));
        assert_eq!(s.text, FINISHED, "{case}");
        assert_eq!(s.report.is_some(), case == "valid", "{case}");
    }
}

#[test]
fn threshold_cannot_promote_an_earlier_answer_or_span_an_unwitnessed_edge() {
    for at in [
        "after opening",
        "after stop",
        "after manifest",
        "after marker",
    ] {
        let mut c = ready();
        let compact = |c: &mut PiCodec, edge| {
            if at == edge {
                out(c, threshold_start());
                out(c, threshold_end());
            }
        };
        let user = opening(&mut c, 1, "started");
        compact(&mut c, "after opening");
        let assistant = stream(&mut c, 2, "stop", &[FINISHED]);
        compact(&mut c, "after stop");
        manifest(&mut c, &[user, assistant], false);
        compact(&mut c, "after manifest");
        report(&mut c, report_body(1, FINISHED));
        compact(&mut c, "after marker");
        origin(&mut c, "settled", 1);
        let s = settle(&mut c, Some(false));
        assert_eq!(s.text, FINISHED);
        assert!(s.report.is_none(), "{at}");
    }
}

#[test]
fn threshold_inside_a_long_steered_run_keeps_only_the_fresh_report() {
    for compact in [false, true] {
        let mut c = PiCodec::new("lead".into(), 1, "session", "/repo");
        origin(&mut c, "ready", 0);
        let user = opening(&mut c, 1, "started");
        let reply = stream(&mut c, 2, "stop", &["Earlier reply"]);
        manifest(&mut c, &[user, reply], false);
        origin(&mut c, "settled", 1);
        assert!(settle(&mut c, Some(false)).report.is_none());

        let mut messages = vec![opening(&mut c, 2, "started")];
        let mut executions = 0;
        for i in 1..=168 {
            let name = match i {
                1..=6 => "todo",
                7..=18 => "codemode",
                82 | 103 | 150 | 151 => "wait",
                _ => "read",
            };
            let mut turn = start_tool(&mut c, i, name);
            executions += 1;
            match name {
                "todo" => {
                    out(&mut c, metadata::custom(i, "todo"));
                }
                "codemode" => {
                    let parent = turn[1]["toolCallId"].as_str().unwrap();
                    let calls: Vec<_> = (1..=if i == 7 { 24 } else { 25 })
                        .map(|j| metadata::nested(&mut c, parent, j))
                        .collect();
                    executions += calls.len();
                    turn[1]["nestedCalls"] = json!({"calls":calls,"complete":true});
                    out(&mut c, metadata::custom(i, "codemode-store"));
                }
                "wait" => wait_marker(&mut c, &turn[1]),
                _ => {}
            }
            let sender = match i {
                10 | 141 => Some(Origin::Director),
                57 | 68 | 75 | 98 | 110 | 113 => Some(Origin::Agent),
                _ => None,
            };
            let steer = sender.map(|sender| {
                let text = format!("Review item {i}");
                let steer = steer_input(&mut c, &text, sender);
                record_input(&mut c, &steer);
                queue(&mut c, &[&text]);
                out(&mut c, queued_receipt(&steer));
                steer
            });
            end_tool(&mut c, &turn, "");
            messages.extend(turn);
            if i == 114 {
                assert_eq!(messages.len(), 236);
                record_input(&mut c, &json!({"type":"get_session_stats","id":"stats"}));
                if compact {
                    out(&mut c, threshold_start());
                }
                out(
                    &mut c,
                    json!({"type":"response","id":"stats","command":"get_session_stats",
                    "success":true,"data":{}}),
                );
                if compact {
                    out(&mut c, threshold_end());
                }
            }
            out(&mut c, json!({"type":"turn_start"}));
            if let Some(steer) = steer {
                let user = user_record(3 * i + 1, steer["message"].as_str().unwrap());
                queue(&mut c, &[]);
                out(&mut c, json!({"type":"message_start","message":user}));
                assert_eq!(user_end(&mut c, &user), [steer["id"].as_str().unwrap()]);
                messages.push(user);
            }
        }
        messages.push(stream(&mut c, 510, "stop", &[FINISHED]));
        assert_eq!((executions, messages.len()), (467, 346));
        manifest(&mut c, &messages, false);
        let mut marker = report_body(2, FINISHED);
        let mut director = authority();
        director.handler = ProjectHandler::Director;
        marker["authority"] = json!(director);
        report(&mut c, marker);
        origin(&mut c, "settled", 2);
        let s = settle(&mut c, Some(false));
        assert_eq!(s.status, TurnStatus::Done);
        assert_eq!(s.text, FINISHED);
        assert_eq!(s.source_message_id.as_deref(), Some("L1m180"));
        assert_eq!(
            s.report,
            Some(ReportWitness {
                authority: director,
                outcome: ReportOutcome::Complete
            }),
            "compact={compact}"
        );
    }
}
