use super::*;

fn events_from_start(w: &World, id: &str) -> Vec<(Value, Value)> {
    let mut c = w.client();
    let zero = json!({"launch":0,"seq":0,"idx":0});
    c.ok("events.subscribe", json!({"ids":[id],"since":{id:zero}}));
    // A bounded quiet window also detects duplicates after the last record.
    c.r.get_ref()
        .set_read_timeout(Some(Duration::from_millis(400)))
        .unwrap();
    let mut events = Vec::new();
    while let Some(note) = c.note() {
        if note["method"] == "event" {
            events.push((
                note["params"]["cursor"].clone(),
                note["params"]["event"].clone(),
            ));
        }
    }
    events
}

#[test]
fn replay_after_deadlines_reproduces_the_live_events() {
    let mut w = World::new();
    let gate = w.pi_gate("emit the untimed dialog after Demi publishes expiry");
    w.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":"two dialogs","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"extension_ui_request","id":"timed","method":"confirm","title":"Quick?","message":"Quick?","timeout":300}},
            {"wait":gate.path()},
            {"record":{"type":"extension_ui_request","id":"next","method":"select","title":"Pick","options":["red","blue"]}}
        ]}),
        json!({"expect":{"type":"extension_ui_response","id":"next","value":"red"},"emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
    ]);
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "two dialogs");
    let release = gate.wait_for_peer();
    let mut subscriber = w.client();
    let zero = json!({"launch":0,"seq":0,"idx":0});
    subscriber.ok(
        "events.subscribe",
        json!({"ids":[id],"since":{id.as_str():zero}}),
    );
    loop {
        let note = subscriber
            .note()
            .expect("Demi must publish the expired dialog");
        if note["params"]["event"]["type"] == "interaction_close"
            && note["params"]["event"]["data"]["outcome"] == "expired"
        {
            break;
        }
    }
    release.release();
    let mut request_id = Value::Null;
    assert!(wait(|| {
        let reqs = c.ok("requests.list", json!({}));
        if let Some(pick) = reqs
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["body"]["request"]["message"] == "Pick")
        {
            request_id = pick["id"].clone();
            return true;
        }
        false
    }));
    c.ok("requests.respond",json!({"requestId":request_id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"red"}}}}));
    c.idle(&id);
    let live = events_from_start(&w, &id);
    let outcomes: Vec<_> = live
        .iter()
        .filter(|(_, event)| event["type"] == "interaction_close")
        .map(|(_, event)| &event["data"]["outcome"])
        .collect();
    assert_eq!(
        outcomes,
        [&json!("expired"), &json!("answered")],
        "{live:?}"
    );
    // Both closes have already happened (and the first deadline is in the
    // past). History must reproduce the exact events and cursors without
    // giving the old launch live authority or starting a new one.
    let pid = common::pi_pid(&w, &id, 1);
    for _ in 0..2 {
        w.restart();
        common::wait_for_child_exit(pid);
        let mut reader = w.client();
        assert_eq!(reader.row(&id)["lifecycle"]["state"], "interrupted");
        assert_eq!(reader.ok("requests.list", json!({"agentId":id})), json!([]));
        assert!(!w.agent_dir(&id).join("launch.2.json").exists());
        assert_eq!(events_from_start(&w, &id), live, "history == live");
    }
}

#[test]
fn abort_during_rate_limit_retry_backoff_or_stream_does_not_stop_the_worker() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    for (task, streaming) in [("abort retry backoff", false), ("abort retry stream", true)] {
        let mut start = vec![
            json!({"reply":{"success":true,"data":{"disposition":"started"}}}),
            json!({"record":{"type":"agent_start"}}),
            json!({"record":{"type":"auto_retry_start","attempt":1,"maxAttempts":2,"delayMs":5000,"errorMessage":"429 rate limit"}}),
        ];
        let mut abort = vec![json!({"reply":{"success":true}})];
        if streaming {
            start.extend([
                json!({"record":{"type":"agent_start"}}),
                json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
                json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"retry streaming"}}}),
            ]);
            abort.extend([
                json!({"record":{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"aborted","errorMessage":"429 rate limit"}}}),
                json!({"record":{"type":"auto_retry_end","success":true,"attempt":2}}),
            ]);
        } else {
            abort.push(json!({"record":{"type":"auto_retry_end","success":false,"attempt":2,"finalError":"Retry cancelled"}}));
        }
        abort.extend([
            json!({"record":{"type":"agent_end","messages":[],"willRetry":false}}),
            json!({"record":{"type":"agent_settled","aborted":true}}),
        ]);
        w.expect_case("worker", vec![
            json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":start}),
            json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
            json!({"expect":{"type":"abort"},"emit":abort}),
        ]);
        let id = c.spawn(&w.path("work"), task);
        if streaming {
            assert!(wait(|| c
                .messages(&id)
                .iter()
                .any(|(_, text)| text == "retry streaming")));
        } else {
            c.until(&id, "retry backoff", |row| row["status"] == "retrying");
        }
        c.ok("agents.interrupt", json!({"id":id}));
        let row = c.idle(&id);
        c.ok("agents.stop", json!({"id":id,"mode":"park"}));
        w.assert_script_exit(&id, 1);
        assert_eq!(row["lifecycle"]["state"], "running");
        let transcript = c.transcript(&id);
        assert!(
            transcript["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| entry["update"]["sessionUpdate"] != "notice"),
            "{transcript}"
        );
    }
}
