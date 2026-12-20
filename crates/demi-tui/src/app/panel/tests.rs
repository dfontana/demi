use super::*;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

fn app() -> App {
    let mut app = App::default();
    app.agents.push(serde_json::from_value(json!({"id":"a","name":"a","role":"worker","depth":0,"harness":"pi","cwd":"/unused","lifecycle":{"state":"running"},"status":"idle","openRequests":0})).unwrap());
    app.selected = Some("a".into());
    app.editor_agent = app.selected.clone();
    app.focus = Focus::Input;
    app.link.connected = true;
    app.editor.set_text("/short");
    app.editor_revision = 12;
    app
}
fn view() -> PanelReply {
    serde_json::from_value(json!({"kind":"view","view":{"instance":"v","rev":1,"title":"Synthetic","rows":[{"id":"1","label":"Beta","actions":[],"details":[]}],"actions":[]}})).unwrap()
}
fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

#[test]
fn menu_discovers_and_opens_only_the_selected_native_mcp_route() {
    let mut a = app();
    a.editor.set_text("do not send this draft");
    let selected = a.selected.clone();
    a.open_mcp_manager();
    assert!(matches!(a.input_owner(), super::super::InputOwner::Panel));
    let Some(Work::Panel {
        generation,
        call: PanelCall {
            agent_id,
            op: PanelOp::Catalog,
        },
    }) = a.panel_work()
    else {
        panic!("read-only catalogue first")
    };
    assert_eq!(Some(agent_id), selected);
    a.panel_reply(
        generation,
        None,
        Ok(PanelReply::Catalog {
            routes: vec![
                PanelRoute {
                    invocation: "mcp:1".into(),
                    route: Some("other".into()),
                },
                PanelRoute {
                    invocation: "mcp".into(),
                    route: Some("exact".into()),
                },
            ],
        }),
    );
    assert!(matches!(a.panel_work(), Some(Work::Panel {
        call: PanelCall { agent_id, op: PanelOp::Open { route } }, ..
    }) if Some(&agent_id) == selected.as_ref() && route == "exact"));
    a.panel_reply(generation, None, Ok(view()));
    assert!(matches!(
        a.panels.sheet.as_ref().unwrap().layer,
        Layer::List
    ));
    a.key(key(KeyCode::Enter)); // no implicit action or send from the list
    a.key(key(KeyCode::Char('/')));
    a.panel_paste("A q");
    assert_eq!(a.panels.sheet.as_ref().unwrap().query, "A q");
    a.key(key(KeyCode::Esc));
    a.key(key(KeyCode::Esc));
    assert!(!a.panels.active());
    assert_eq!(a.editor.text(), "do not send this draft");
    assert_eq!(a.editor_revision, 12);
    assert_eq!(a.selected, selected);
    assert!(a.pending.is_none() && a.send_wait.is_none());
    assert!(matches!(
        a.panel_work(),
        Some(Work::Panel {
            call: PanelCall {
                op: PanelOp::Close { .. },
                ..
            },
            ..
        })
    ));
}

#[test]
fn missing_or_stale_mcp_route_has_only_a_read_only_attach_explanation() {
    for route in [None, Some("collision".into())] {
        let mut a = app();
        a.editor.set_text("/mcp");
        a.open_mcp_manager();
        let Some(Work::Panel { generation, .. }) = a.panel_work() else {
            panic!()
        };
        a.panel_reply(
            generation,
            None,
            Ok(PanelReply::Catalog {
                routes: vec![PanelRoute {
                    invocation: if route.is_some() { "mcp:2" } else { "mcp" }.into(),
                    route,
                }],
            }),
        );
        let text: String = draw_panel(&mut a, 40, 8)
            .content
            .into_iter()
            .map(|c| c.symbol().to_owned())
            .collect();
        assert!(text.contains("No native /mcp route"));
        assert!(text.contains("Space a a"));
        let compact: String = draw_panel(&mut a, 40, 3)
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(compact.contains("Esc, Space a a"));
        for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Char('a')] {
            assert!(a.key(key(code)).is_none());
        }
        assert!(a.panel_work().is_none());
        a.key(key(KeyCode::Esc));
        assert_eq!(a.editor.text(), "/mcp");
        assert_eq!(a.selected, Some("a".into()));
        assert!(a.pending.is_none() && a.send_wait.is_none());
    }
}

#[test]
fn missing_mcp_offers_attach_by_lifecycle_not_creation_origin() {
    for name_revision in [None, Some(1)] {
        for starting in [false, true] {
            let mut a = app();
            a.editor.set_text("/mcp");
            a.agents[0].lightweight_name_revision = name_revision;
            a.open_mcp_manager();
            let Some(Work::Panel { generation, .. }) = a.panel_work() else {
                panic!("expected exact MCP catalog read");
            };
            a.panel_reply(generation, None, Ok(PanelReply::Catalog { routes: vec![] }));
            if starting {
                a.agents[0].lifecycle = Lifecycle::Starting;
            }
            for height in [3, 8] {
                let text: String = draw_panel(&mut a, 40, height)
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                let status = if height == 3 && !starting {
                    "Unavailable · Esc, Space a a"
                } else {
                    "No native /mcp route"
                };
                assert!(text.contains(status), "{text}");
                assert_eq!(text.contains("Space a a"), !starting, "{text}");
            }
            assert!(a.panel_work().is_none() && a.pending.is_none());
            assert_eq!(a.editor.text(), "/mcp");
        }
    }
}

#[test]
fn mcp_uses_a_full_width_rule_and_keeps_chat_and_guidance_on_phone() {
    use ratatui::{Terminal, backend::TestBackend};

    for (width, height) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let mut a = app();
        a.agents[0].name =
            "A long recipient 🧩 name that would otherwise crowd out the controls".into();
        a.editor.set_text("keep this draft");
        a.open_mcp_manager();
        let Some(Work::Panel { generation, .. }) = a.panel_work() else {
            panic!()
        };
        a.panel_reply(generation, None, Ok(PanelReply::Catalog { routes: vec![] }));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| a.draw(frame)).unwrap();
        let rows: Vec<String> = terminal
            .backend()
            .buffer()
            .content
            .chunks_exact(width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect();
        let header = rows
            .iter()
            .position(|row| row.starts_with("/mcp · "))
            .unwrap();
        assert!(rows[header].ends_with('─'));
        assert!(rows[header + 1].starts_with("No native /mcp route"));
        assert!(rows.iter().any(|row| row.contains("Space a a")));
        assert!(
            rows.iter()
                .position(|row| row.contains("keep this draft"))
                .unwrap()
                > header
        );
        assert!(
            !rows[header..usize::from(a.hit_rects.input_rect.y)]
                .iter()
                .any(|row| row.starts_with('└') || row.starts_with('┌'))
        );
    }
}

#[test]
fn parked_non_pi_or_offline_manager_never_issues_panel_work() {
    for case in ["parked", "claude", "offline"] {
        let mut a = app();
        match case {
            "parked" => a.agents[0].lifecycle = Lifecycle::Parked { auto: None },
            "claude" => a.agents[0].harness = HarnessId::Claude,
            "offline" => a.link.connected = false,
            _ => unreachable!(),
        }
        a.open_mcp_manager();
        a.check_panel_target();
        assert!(a.panels.active());
        assert!(a.panel_work().is_none());
        a.panel_key(key(KeyCode::Esc));
        assert_eq!(a.editor.text(), "/short");
        assert!(!a.panels.active() && a.pending.is_none());
    }
}

#[test]
fn changing_recipient_after_mcp_discovery_cannot_open_the_old_route() {
    let mut a = app();
    a.open_mcp_manager();
    let Some(Work::Panel { generation, .. }) = a.panel_work() else {
        panic!()
    };
    a.selected = Some("b".into());
    a.panel_reply(
        generation,
        None,
        Ok(PanelReply::Catalog {
            routes: vec![PanelRoute {
                invocation: "mcp".into(),
                route: Some("old".into()),
            }],
        }),
    );
    assert!(!a.panels.active());
    assert!(a.panel_work().is_none());
}

#[test]
fn active_job_hides_actions_and_only_visible_cancel_is_sent() {
    let mut a = app();
    a.open_mcp_manager();
    let generation = a.panels.generation;
    let view: PanelView = serde_json::from_value(json!({
        "instance":"v","rev":1,"title":"Fixture","rows":[],
        "actions":[{"actionRef":"restart","label":"Restart","key":"R"}],
        "job":{"job":"j","phase":"waitingForBrowser","canCancel":true},
    }))
    .unwrap();
    // Complete the catalogue/open lane before making the view available.
    a.panel_work();
    a.panel_reply(
        generation,
        None,
        Ok(PanelReply::Catalog {
            routes: vec![PanelRoute {
                invocation: "mcp".into(),
                route: Some("exact".into()),
            }],
        }),
    );
    a.panel_work();
    let mut opening = view.clone();
    opening.job = None;
    a.panel_reply(generation, None, Ok(PanelReply::View { view: opening }));
    a.panel_reply(
        generation,
        None,
        Ok(PanelReply::Job {
            job: view.job.clone().unwrap(),
        }),
    );
    assert!(matches!(
        a.panel_work(),
        Some(Work::Panel {
            call: PanelCall {
                op: PanelOp::Read { .. },
                ..
            },
            ..
        })
    ));
    a.panel_reply(generation, None, Ok(PanelReply::View { view }));
    draw_panel(&mut a, 40, 2); // only a status line fits
    a.panel_key(key(KeyCode::Char('c')));
    assert!(a.panel_work().is_none());
    let text: String = draw_panel(&mut a, 40, 9)
        .content
        .into_iter()
        .map(|c| c.symbol().to_owned())
        .collect();
    assert!(text.contains("Waiting for browser"));
    assert!(text.contains("Closing does not cancel the job"));
    assert!(!text.contains("Restart"));
    a.panel_key(key(KeyCode::Char('R')));
    assert!(a.panel_work().is_none());
    a.panel_key(key(KeyCode::Char('c')));
    assert!(matches!(a.panel_work(), Some(Work::Panel {
        call: PanelCall { op: PanelOp::CancelJob { ref job, .. }, .. }, ..
    }) if job == "j"));
    draw_panel(&mut a, 40, 9);
    a.panel_key(key(KeyCode::Char('c')));
    assert!(a.panel_work().is_none());
}

#[test]
fn filter_is_local_and_stale_open_cannot_steal_another_composer() {
    let mut a = app();
    a.begin_panel("a".into(), "fixture", "");
    let Some(Work::OpenPanel { generation, .. }) = a.panel_work() else {
        panic!()
    };
    a.panel_reply(generation, None, Ok(view()));
    assert!(matches!(
        a.panels.sheet.as_ref().unwrap().layer,
        Layer::Filter
    ));
    a.panel_paste("R q / paste");
    a.panel_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(a.panels.sheet.as_ref().unwrap().query, "R q / paste");
    assert!(a.pending.is_none() && !a.quit);
    assert!(a.panel_work().is_none());
    a.panel_key(key(KeyCode::Esc));
    a.panel_key(key(KeyCode::Esc));
    assert!(!a.panels.active());
    assert_eq!(a.editor.text(), "/short");
    assert_eq!(a.editor_revision, 12);
    a.selected = Some("b".into());
    a.panel_reply(generation, None, Ok(view()));
    assert!(!a.panels.active());
}

#[test]
fn dismissal_revokes_inflight_apply_and_accepted_read_loss_is_unknown() {
    for inflight in [true, false] {
        let mut a = app();
        a.begin_panel("a".into(), "fixture", "");
        let generation = a.panels.generation;
        let aborted = Arc::new(AtomicBool::new(false));
        let seen = aborted.clone();
        a.panel_reply(
            generation,
            Some(Box::new(move || seen.store(true, Ordering::Relaxed))),
            Ok(view()),
        );
        if inflight {
            let s = a.panels.sheet.as_mut().unwrap();
            s.loading = true;
            s.sent_apply = true;
            a.dismiss_panel();
            assert!(aborted.load(Ordering::Relaxed));
            assert!(a.notice_text().contains("outcome unknown"));
        } else {
            a.panel_reply(
                generation,
                None,
                Ok(PanelReply::Job {
                    job: PanelJob {
                        job: "j".into(),
                        phase: PanelPhase::Working,
                        can_cancel: false,
                    },
                }),
            );
            a.panel_reply(generation, None, Err("NOT DISPLAYED".into()));
            assert!(
                a.panels
                    .sheet
                    .as_ref()
                    .unwrap()
                    .notice
                    .contains("Outcome unknown")
            );
        }
    }
}

#[test]
fn first_apply_unknown_survives_dismissal_or_subscription_loss() {
    for result in [
        Ok(PanelReply::Refused {
            reason: PanelRefusal::Unknown,
        }),
        Err("lost".into()),
    ] {
        let mut a = app();
        a.begin_panel("a".into(), "fixture", "");
        let g = a.panels.generation;
        a.panel_reply(g, None, Ok(view()));
        a.panels.sheet.as_mut().unwrap().sent_apply = true;
        a.panel_reply(g, None, result);
        assert!(a.panels.possible());
        a.lost("Link lost".into());
        assert!(
            a.notice_text().contains("outcome unknown"),
            "{}",
            a.notice_text()
        );
        assert_eq!(
            a.issue_origins().next(),
            Some(&RecoveryOrigin::Panel("a".into()))
        );
        assert!(!a.link.connected);
        assert!(a.link.problem.is_some());
    }
}

#[test]
fn a_known_failed_or_unsent_panel_decision_does_not_create_recovery() {
    for dispatched in [false, true] {
        let mut a = app();
        a.begin_panel("a".into(), "fixture", "");
        let generation = a.panels.generation;
        a.panel_reply(generation, None, Ok(view()));
        let sheet = a.panels.sheet.as_mut().unwrap();
        sheet.loading = true;
        sheet.sent_apply = true;
        if dispatched {
            a.panel_reply(
                generation,
                None,
                Ok(PanelReply::Refused {
                    reason: PanelRefusal::Stale,
                }),
            );
        } else {
            a.panel_not_dispatched(generation);
        }
        a.dismiss_panel();
        assert!(a.issue_origins().next().is_none());
    }
}

#[test]
fn command_worker_closure_discards_an_unsent_panel_apply() {
    let mut a = app();
    a.begin_panel("a".into(), "fixture", "");
    let generation = a.panels.generation;
    a.panel_reply(generation, None, Ok(view()));
    a.panels.sheet.as_mut().unwrap().next = Some(PanelOp::Apply {
        instance: "v".into(),
        plan: "once".into(),
    });
    a.command_lane = super::super::sync::CommandLane::Closed;
    a.panel_worker_closed();
    let sheet = a.panels.sheet.as_ref().unwrap();
    assert!(sheet.blocked && sheet.next.is_none());
    assert!(sheet.notice.contains("not attempted"));
    a.dismiss_panel();
    assert!(a.panel_work().is_none());
    assert!(a.issue_origins().next().is_none());
    assert_eq!(a.editor.text(), "/short");
    assert_eq!(a.editor_revision, 12);
}

fn draw_panel(a: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| a.draw_panel(f, Rect::new(0, height, width, 0), 0))
        .unwrap();
    terminal.backend().buffer().clone()
}

#[test]
fn direct_space_is_one_choice_bound_to_instance_row_revision_and_the_enabled_action() {
    for case in [
        "match",
        "revision",
        "instance",
        "disabled",
        "row",
        "stale",
        "busy-apply",
        "repeat",
        "short",
        "resize",
    ] {
        let mut a = app();
        a.begin_panel("a".into(), "fixture", "");
        let g = a.panels.generation;
        let v:PanelView=serde_json::from_value(json!({"instance":"v","rev":1,"title":"Fixture","rows":[
            {"id":"x","label":"One","actions":[{"actionRef":"toggle","label":"Enable","direct":true}],"details":[]},
            {"id":"y","label":"Two","actions":[],"details":[]}],"actions":[]})).unwrap();
        a.panel_reply(g, None, Ok(PanelReply::View { view: v.clone() }));
        a.panel_key(key(KeyCode::Char('O')));
        a.panel_key(key(KeyCode::Down));
        draw_panel(&mut a, 40, if case == "short" { 3 } else { 10 });
        let mut space = key(KeyCode::Char(' '));
        if case == "repeat" {
            space.kind = crossterm::event::KeyEventKind::Repeat;
        }
        a.panel_key(space);
        if case == "repeat" || case == "short" {
            assert!(a.panel_work().is_none());
            continue;
        }
        assert!(
            matches!(a.panel_work(),Some(Work::Panel{call:PanelCall{op:PanelOp::Prepare{rev:1,action_ref,..},..},..}) if action_ref=="toggle")
        );
        a.panel_key(key(KeyCode::Char(' ')));
        assert!(
            a.panel_work().is_none(),
            "no second gesture admitted while preparing"
        );
        let s = a.panels.sheet.as_mut().unwrap();
        match case {
            "row" => s.selected = Some("y".into()),
            "disabled" => {
                s.view.as_mut().unwrap().rows[0].actions[0].disabled_reason = Some("Changed".into())
            }
            _ => {}
        }
        if case == "resize" {
            a.panels.reset_review();
            draw_panel(&mut a, 40, 3);
        }
        let reply = if case == "stale" {
            PanelReply::Refused {
                reason: PanelRefusal::Stale,
            }
        } else {
            PanelReply::Prepared {
                prepared: PanelPrepared {
                    instance: if case == "instance" {
                        "old".into()
                    } else {
                        "v".into()
                    },
                    rev: if case == "revision" { 2 } else { 1 },
                    plan: "once".into(),
                    review: PanelReview {
                        change: "Enable".into(),
                        location: "Session".into(),
                    },
                },
            }
        };
        a.panel_reply(g, None, Ok(reply));
        if case == "match" || case == "busy-apply" {
            assert!(
                matches!(a.panel_work(),Some(Work::Panel{call:PanelCall{op:PanelOp::Apply{plan,..},..},..}) if plan=="once")
            );
            a.panel_key(key(KeyCode::Char(' ')));
            if case == "busy-apply" {
                a.panel_reply(
                    g,
                    None,
                    Ok(PanelReply::Refused {
                        reason: PanelRefusal::Busy,
                    }),
                );
            } else {
                a.panel_reply(g, None, Err("lost apply".into()));
                assert!(a.panels.possible());
            }
        }
        if matches!(case, "stale" | "busy-apply") {
            assert!(
                matches!(
                    a.panel_work(),
                    Some(Work::Panel {
                        call: PanelCall {
                            op: PanelOp::Read { .. },
                            ..
                        },
                        ..
                    })
                ),
                "refresh only, no replay"
            );
            a.panel_reply(g, None, Ok(PanelReply::View { view: v }));
            assert_eq!(a.panels.sheet.as_ref().unwrap().query, "O");
            assert!(a.panel_work().is_none());
            draw_panel(&mut a, 40, 10);
            a.panel_key(key(KeyCode::Char(' ')));
            assert!(
                matches!(
                    a.panel_work(),
                    Some(Work::Panel {
                        call: PanelCall {
                            op: PanelOp::Prepare { .. },
                            ..
                        },
                        ..
                    })
                ),
                "fresh press starts a new plan"
            );
        }
        assert!(a.panel_work().is_none(), "no retry: {case}");
    }
}

#[test]
fn stale_shortcut_cannot_dispatch_a_different_action() {
    let mut a = app();
    a.begin_panel("a".into(), "fixture", "");
    let g = a.panels.generation;
    let view:PanelView=serde_json::from_value(json!({"instance":"v","rev":1,"title":"Fixture","rows":[{"id":"x","label":"One","actions":[{"actionRef":"specific","label":"Example","key":"Z"}],"details":[]}],"actions":[]})).unwrap();
    a.panel_reply(g, None, Ok(PanelReply::View { view }));
    a.panel_key(key(KeyCode::Down));
    draw_panel(&mut a, 40, 10);
    a.panel_key(key(KeyCode::Char('A')));
    assert!(a.panel_work().is_none());
    a.panel_key(key(KeyCode::Char('Z')));
    assert!(
        matches!(a.panel_work(),Some(Work::Panel{call:PanelCall{op:PanelOp::Prepare{action_ref,..},..},..}) if action_ref=="specific")
    );
    a.panels.sheet.as_mut().unwrap().view.as_mut().unwrap().rows[0].actions[0].key = None;
    a.panel_reply(
        g,
        None,
        Ok(PanelReply::Prepared {
            prepared: PanelPrepared {
                instance: "v".into(),
                rev: 1,
                plan: "unused".into(),
                review: PanelReview {
                    change: "Change".into(),
                    location: "Here".into(),
                },
            },
        }),
    );
    assert!(matches!(
        a.panels.sheet.as_ref().unwrap().layer,
        Layer::List
    ));
    assert!(a.panel_work().is_none());
}

#[test]
fn only_visible_enabled_panel_keys_dispatch_without_a_selected_row() {
    let mut a = app();
    a.begin_panel("a".into(), "fixture", "");
    let g = a.panels.generation;
    let view: PanelView = serde_json::from_value(
        json!({"instance":"v","rev":1,"title":"Fixture","rows":[],"actions":[
            {"actionRef":"clear","label":"Clear","key":"C","disabledReason":"Nothing to clear"},
            {"actionRef":"prune","label":"Remove completed","key":"D"},
            {"actionRef":"plain","label":"No shortcut"}
        ]}),
    )
    .unwrap();
    a.panel_reply(g, None, Ok(PanelReply::View { view }));
    a.panel_key(key(KeyCode::Tab)); // never a hidden selector or filter exit
    assert!(matches!(
        a.panels.sheet.as_ref().unwrap().layer,
        Layer::Filter
    ));
    a.panel_key(key(KeyCode::Enter));
    draw_panel(&mut a, 10, 6); // D's caption doesn't fit
    a.panel_key(key(KeyCode::Char('D')));
    assert!(a.panel_work().is_none());
    draw_panel(&mut a, 40, 10);
    for code in [
        KeyCode::Char('C'),
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Enter,
        KeyCode::Char(' '),
    ] {
        a.panel_key(key(code));
        assert!(a.panel_work().is_none());
    }
    a.panel_key(key(KeyCode::Char('D')));
    assert!(
        matches!(a.panel_work(),Some(Work::Panel{call:PanelCall{op:PanelOp::Prepare{action_ref,..},..},..}) if action_ref=="prune")
    );
}

#[test]
fn popup_scrolls_themed_rows_and_packs_only_visible_hotkeys_on_resize() {
    use ratatui::style::Modifier;
    let mut a = app();
    a.begin_panel("a".into(), "fixture", "");
    let data = json!({"instance":"v","rev":1,"title":"Fixture","actions":[
        {"actionRef":"yes","label":"Refresh","key":"R"},
        {"actionRef":"no","label":"Auth","key":"A","disabledReason":"Offline"}
    ],"rows":(0..24).map(|i|json!({"id":i.to_string(),"label":format!("row {i:02}"),"state":"Ready","actions":[],"details":[]})).collect::<Vec<_>>()});
    let g = a.panels.generation;
    a.panel_reply(
        g,
        None,
        Ok(PanelReply::View {
            view: serde_json::from_value(data).unwrap(),
        }),
    );
    a.panel_key(key(KeyCode::Enter));
    for _ in 0..22 {
        a.panel_key(key(KeyCode::Down));
    }
    fn cells(buf: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }
    let b = draw_panel(&mut a, 64, 18);
    let top = 18 - 1 - 1 - POPUP_ROWS as u16;
    assert!(cells(&b, top).contains("↑/↓ choose"));
    assert_eq!(b[(0, top)].fg, theme::ACCENT_COLOR);
    assert!(cells(&b, top + 1).contains("row 15"));
    let selected = top + POPUP_ROWS as u16;
    assert!(cells(&b, selected).contains("row 22 · Ready"));
    assert!(b[(2, selected)].modifier.contains(Modifier::REVERSED));
    assert_eq!(b[(2, selected)].fg, theme::ACCENT_COLOR);
    assert!(b[(11, selected)].modifier.contains(Modifier::DIM));
    let hints = selected + 1;
    let line = cells(&b, hints);
    assert!(line.contains("R: Refresh · A: Auth (Offline)"));
    assert_eq!(b[(0, hints)].fg, theme::ACCENT_COLOR);
    assert!(
        b[(
            line[..line.find("A:").unwrap()].chars().count() as u16,
            hints
        )]
            .modifier
            .contains(Modifier::DIM)
    );
    a.panel_key(key(KeyCode::Char('A')));
    assert!(a.panel_work().is_none());

    let wheel = crossterm::event::MouseEventKind::ScrollUp;
    a.mouse(wheel, 2, hints);
    assert_eq!(
        a.panels.sheet.as_ref().unwrap().selected.as_deref(),
        Some("22")
    );
    a.mouse(wheel, 2, selected);
    assert_eq!(
        a.panels.sheet.as_ref().unwrap().selected.as_deref(),
        Some("21")
    );
    // No action can be prepared against the old displayed row after a wheel.
    a.panel_key(key(KeyCode::Char('R')));
    assert!(a.panel_work().is_none());
    a.panel_key(key(KeyCode::Down));

    // Narrowing the same open popup preserves the selected row and drops
    // captions that cannot fit. With no room even the old binding disappears.
    let clipped = draw_panel(&mut a, 9, 4);
    assert!(cells(&clipped, 3).contains("row 22"));
    assert!(!cells(&clipped, 3).contains("Refresh"));
    a.panel_key(key(KeyCode::Char('R')));
    assert!(a.panel_work().is_none());
    let tiny = draw_panel(&mut a, 10, 1);
    assert!(
        cells(&tiny, 0).trim().is_empty() && a.panels.sheet.as_ref().unwrap().visible.is_none()
    );
    a.panel_key(key(KeyCode::Char('/')));
    a.panel_paste("row 22");
    let filtered = draw_panel(&mut a, 64, 18);
    assert!(cells(&filtered, 15).contains("↓/Enter browse"));
    assert!(cells(&filtered, 16).contains("Filter: row 22"));
    assert!(cells(&filtered, 17).contains("row 22 · Ready"));
    assert!(a.panels.sheet.as_ref().unwrap().visible.is_none());

    // Five lines are usable for a labelled rule, filter, result, notice,
    // and binding. The sixth line goes back to history, not a bottom border.
    for _ in 0..3 {
        a.panel_key(key(KeyCode::Backspace));
    }
    a.panel_key(key(KeyCode::Enter));
    a.panels.sheet.as_mut().unwrap().notice = "Current status".into();
    for h in [5, 6] {
        let b = draw_panel(&mut a, 64, h);
        assert!(cells(&b, h - 5).starts_with("Fixture"));
        assert!(cells(&b, h - 4).starts_with("Filter: row"));
        assert!(cells(&b, h - 3).starts_with("row 22"));
        assert!(cells(&b, h - 2).starts_with("Current status"));
        assert!(cells(&b, h - 1).starts_with("R: Refresh"));
    }
}
