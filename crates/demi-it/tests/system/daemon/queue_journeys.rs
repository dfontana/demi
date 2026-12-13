//! Owner Send and Interrupt against the real daemon and a scripted Pi queue.

use super::{World, agent_msg, json, prompt_record, text_case, wait};

#[test]
fn refused_clear_cannot_return_speculative_text_or_complete_the_next_receipt() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let task = "busy during queue edit";
    w.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(task)}
        ]}),
        json!({"expect":{"type":"clear_queue"},"emit":[
            {"reply":{"success":false,"error":"queue unavailable","data":{"steering":["not cleared"],"followUp":[]}}}
        ]}),
        json!({"expect":{"type":"clear_queue"},"emit":[
            {"reply":{"success":true,"data":{"steering":["mine"],"followUp":[]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]})
    ]);
    let id = owner.spawn_named(&w.path("work"), task, "target");
    owner.working(&id);
    let first = owner.request("agents.dequeue", json!({"id":id}));
    let second = owner.ok("agents.dequeue", json!({"id":id}));
    owner.idle(&id);
    w.check_script_exit("target");
    assert!(first.is_err(), "a failed clear was acknowledged: {first:?}");
    assert_eq!(second["cleared"], json!(["mine"]));
}

#[test]
fn lost_dequeue_is_not_acknowledged_by_the_next_interrupt_or_by_exit() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let task = "busy during overlapping queue clears";
    let first_write = w.pi_gate("receive first clear without replying");
    w.expect_case(
        "worker",
        vec![
            json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
                {"reply":{"success":true,"data":{"disposition":"started"}}},
                {"record":{"type":"agent_start"}},
                {"record":prompt_record(task)}
            ]}),
            json!({"expect":{"type":"clear_queue"},"emit":[{"wait":first_write.path()}]}),
            json!({"expect":{"type":"clear_queue"},"emit":[
                {"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}
            ]}),
            json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ],"disconnect":true}),
        ],
    );

    let id = owner.spawn_named(&w.path("work"), task, "target");
    owner.working(&id);
    let mut editor = w.client();
    let target = id.clone();
    let first = std::thread::spawn(move || editor.request("agents.dequeue", json!({"id":target})));
    first_write.release(); // Pi received the dequeue before the interrupt was submitted.
    let second = owner.request("agents.interrupt", json!({"id":id}));
    let first = first.join().unwrap();
    w.assert_script_exit(&id, 1);
    assert!(
        first.is_err(),
        "the lost dequeue was acknowledged: {first:?}; interrupt: {second:?}"
    );
    assert_eq!(second.unwrap()["cleared"], json!([]));
}

fn partial_clear_world(tree: bool) -> (World, super::Client, String, crate::common::PiGate) {
    let mut w = World::sandbox();
    w.start();
    let mut owner = w.client();
    let director = tree.then(|| super::ensure_director(&mut owner));
    let abort = w.pi_gate("Interrupt receipt precedes settlement");
    w.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":"long task","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record("long task")}
        ]}),
        json!({"expect":{"type":"prompt","message":"recoverable","streamingBehavior":"steer"},"emit":[
            {"record":{"type":"queue_update","steering":["recoverable"],"followUp":[]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
        json!({"expect":{"type":"prompt","message":"original","streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":["recoverable"],"followUp":["transformed"]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
        json!({"expect":{"type":"clear_queue"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":[]}},
            {"reply":{"success":true,"data":{"steering":["recoverable"],"followUp":["transformed"]}}}
        ]}),
        json!({"expect":{"type":"abort"},"emit":[
            {"wait":abort.path()},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]})
    ]);
    let id = if let Some(root) = director {
        owner.idle(&root);
        let id = w
            .agent_client(&root)
            .spawn_named(&w.path("work"), "long task", "target");
        let settled = format!(
            "<agent-result id=\"{id}\" name=\"target\" turn=\"1\" status=\"aborted\">\n\n</agent-result>"
        );
        w.expect_case("director",vec![json!({"expect":{"type":"prompt","message":settled,"streamingBehavior":"followUp"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"handled"}}}
        ]})]);
        id
    } else {
        owner.spawn_named(&w.path("work"), "long task", "target")
    };
    owner.working(&id);
    w.ok(&["message", "send", "--steer", "target", "recoverable"]);
    owner.ok(
        "agents.send",
        json!({"id":id,"text":"original","mode":"follow_up"}),
    );
    (w, owner, id, abort)
}

#[test]
fn tree_interrupt_warns_the_director_about_omitted_messages() {
    use crate::pty::{ESC, TuiPty};

    let (w, mut owner, id, abort) = partial_clear_world(true);
    let mut tui = TuiPty::spawn(&w, 26, 132, &[("TERM", "xterm-256color")]);
    let show = |tui: &mut TuiPty, text: &str| tui.wait_for(text, super::WAIT, |t| t.shown(text));
    show(&mut tui, "To director  ");
    tui.send(b" tx");
    show(&mut tui, "Interrupt tree at director");
    show(&mut tui, "1 candidate(s), 1 skipped");
    show(&mut tui, "Enter interrupt");
    assert_eq!(owner.row(&id)["queued"].as_array().unwrap().len(), 2);
    tui.key(b"\r");
    show(
        &mut tui,
        "Interrupt tree at director: 1 of 2 requested, 1 skipped",
    );
    tui.key(b" cn");
    show(&mut tui, "queued message(s) returned to their drafts");
    show(&mut tui, "unknown senders omitted");
    tui.key(ESC);
    tui.key(b" l");
    show(&mut tui, "Issue details");
    show(&mut tui, "did not identify every sender");
    assert!(!tui.shown("Check:"));
    assert_ne!(owner.row(&id)["status"], "idle");
    abort.release();
    owner.idle(&id);
    tui.key(ESC);
    assert!(tui.quit().success());
    w.check_script_exit("target");
}

#[test]
fn interrupt_returns_a_safe_subset_and_warns_before_abort_settles() {
    let (w, mut owner, id, abort) = partial_clear_world(false);
    let out = w.demi(&["message", "interrupt", "target"]);
    assert_ne!(owner.row(&id)["status"], "idle");
    abort.release();
    owner.idle(&id);
    w.check_script_exit("target");
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("target:") && stderr.contains("did not identify every sender"),
        "{stderr}"
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "target: cleared from the queue: recoverable\ntarget: interrupt requested\n"
    );
}

#[test]
fn interrupt_returns_only_the_unconsumed_follow_up_when_wire_text_collides() {
    interrupt_after_steer(true);
}

#[test]
fn interrupt_returns_only_the_unconsumed_follow_up_with_distinct_wire_text() {
    interrupt_after_steer(false);
}

fn interrupt_after_steer(same_wire_text: bool) {
    let mut w = World::new();
    let cwd = w.path("work");
    text_case(&w, "peer initial task", "peer ready");
    w.start();
    let mut owner = w.client();
    let peer = owner.spawn_named(&cwd, "peer initial task", "peer");
    owner.idle_after_reply(&peer, "peer ready");

    let task = "busy turn with both Pi queue lanes";
    let note = "peer follow-up";
    let follow_up = agent_msg("peer", &peer, note);
    let steer = if same_wire_text {
        follow_up.as_str()
    } else {
        "owner steer"
    };
    let consume = w.pi_gate("consume steering lane");
    w.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(task)}
        ]}),
        json!({"expect":{"type":"prompt","message":follow_up,"streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":[follow_up]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
        json!({"expect":{"type":"prompt","message":steer,"streamingBehavior":"steer"},"emit":[
            {"record":{"type":"queue_update","steering":[steer],"followUp":[follow_up]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}},
            {"wait":consume.path()},
            // Pi publishes the smaller queue before the consumed user message,
            // which has no request ID or lane of its own.
            {"record":{"type":"queue_update","steering":[],"followUp":[follow_up]}},
            {"record":{"type":"message_start","message":prompt_record(steer)["message"]}},
            {"record":prompt_record(steer)}
        ]}),
        json!({"expect":{"type":"clear_queue"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":[]}},
            {"reply":{"success":true,"data":{"steering":[],"followUp":[follow_up]}}}
        ]}),
        json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]})
    ]);

    let mut from_peer = w.agent_client(&peer);
    let target = from_peer.spawn_named(&cwd, task, "target");
    owner.working(&target);
    from_peer.ok(
        "agents.send",
        json!({"id":target,"text":note,"mode":"follow_up"}),
    );
    w.ok(&["message", "send", "--steer", "target", steer]);
    let both = owner.until(&target, "both queue lanes visible", |row| {
        row["queued"]
            .as_array()
            .is_some_and(|queue| queue.len() == 2)
    });
    // The peer has sent its last message; prevent an unrelated automatic
    // child-result push after the interrupt from racing the script checks.
    owner.ok("agents.stop", json!({"id":peer,"mode":"kill"}));
    consume.release();
    assert!(
        wait(|| owner.user_texts(&target).iter().any(|t| t == steer)),
        "the steering message must be consumed before Interrupt"
    );

    let output = w.ok(&["message", "interrupt", "target"]);
    owner.idle(&target);
    w.check_script_exit("target");
    assert_eq!(
        output,
        format!(
            "target: cleared from the queue: [queued by peer] {note}\ntarget: interrupt requested\n"
        ),
        "Interrupt must return the remaining peer follow-up with its sender, not as owner text"
    );
    assert_eq!(both["queued"][0]["followUp"], false, "{both}");
    assert_eq!(both["queued"][0]["origin"], "human", "{both}");
    assert_eq!(both["queued"][1]["followUp"], true, "{both}");
    assert_eq!(both["queued"][1]["origin"], "agent", "{both}");
}
