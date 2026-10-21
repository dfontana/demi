//! Actual offline product orchestration, not legacy grant-based spawn fixtures.
use anyhow::Result;
use async_trait::async_trait;
use demi_core::{native::NativeToolResult, native_policy::*, tasks::*, *};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, broadcast};

#[derive(Clone)]
struct Action {
    call: Option<(&'static str, Value)>,
    call_id: Option<String>,
    gate: Option<Arc<Semaphore>>,
    text: String,
}
impl Action {
    fn call(name: &'static str, args: Value) -> Self {
        Self {
            call: Some((name, args)),
            call_id: None,
            gate: None,
            text: "proposal".into(),
        }
    }
    fn reply(text: impl Into<String>) -> Self {
        Self {
            call: None,
            call_id: None,
            gate: None,
            text: text.into(),
        }
    }
}
struct Fixture {
    actions: Mutex<HashMap<String, VecDeque<Action>>>,
    requests: Mutex<Vec<ProviderRequest>>,
    mail: Mutex<Vec<Mail>>,
}
impl Fixture {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            actions: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            mail: Mutex::new(Vec::new()),
        })
    }
    fn push(&self, name: &str, action: Action) {
        self.actions
            .lock()
            .unwrap()
            .entry(name.into())
            .or_default()
            .push_back(action);
    }
}
#[async_trait]
impl Provider for Fixture {
    async fn summarize(
        &self,
        _: Work,
        request: ProviderRequest,
        _: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<ProviderResponse, ProviderFailure> {
        assert!(valid_context(&request.context));
        Ok(ProviderResponse{text:"Nonverbatim fixture: prior delegation receipts and status observations are source-bound; receipts are acceptance, not completion. Continue from the exact latest exchange and pending notices; original outcomes remain inspectable.".into(),response_id:None,usage:ProviderUsage{input_tokens:None,output_tokens:None,total_tokens:None},tool_calls:vec![]})
    }
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "fixed".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        w: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        self.mail.lock().unwrap().extend(w.mail.clone());
        assert!(valid_context(&request.context));
        let index = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request);
            requests.len()
        };
        let action = self
            .actions
            .lock()
            .unwrap()
            .entry(w.agent.name.clone())
            .or_default()
            .pop_front()
            .unwrap_or_else(|| Action::reply("done"));
        if let Some(gate) = action.gate {
            gate.acquire().await.unwrap().forget();
        }
        let response = ProviderResponse {
            text: action.text,
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: action
                .call
                .map(|(name, args)| ProposedToolCall {
                    id: action.call_id.unwrap_or_else(|| format!("call-{index}")),
                    name: name.into(),
                    arguments_json: args.to_string(),
                })
                .into_iter()
                .collect(),
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
struct Host;
#[async_trait]
impl NativeTaskHost for Host {
    async fn execute(
        &self,
        _: &Store,
        dispatch: &NativeToolDispatch,
        _: NativeStop,
    ) -> Result<NativeToolResult> {
        assert!(dispatch.context().role.allows(NativeAccess::Work));
        Ok(NativeToolResult::Output("{}".into()))
    }
}
fn tools() -> Vec<NativeTool> {
    vec![
        NativeTool {
            definition: ToolDefinition {
                name: "inspect".into(),
                description: "inspect".into(),
                parameters_json: r#"{"type":"object"}"#.into(),
            },
            access: NativeAccess::Inspect,
        },
        NativeTool {
            definition: ToolDefinition {
                name: "mutate".into(),
                description: "ordinary work".into(),
                parameters_json: r#"{"type":"object"}"#.into(),
            },
            access: NativeAccess::Work,
        },
    ]
}
async fn send(s: &Store, id: &str, text: &str) {
    s.execute(
        &uuid::Uuid::new_v4().to_string(),
        Command::Send {
            target_id: id.into(),
            source_id: None,
            text: text.into(),
        },
    )
    .await
    .unwrap();
}
async fn root(s: &Store) -> String {
    s.execute(
        "root",
        Command::CreateRoot {
            name: "emissary".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn wait(s: &Store, id: &str, state: AgentState) {
    let waited = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if s.snapshot(id).await.unwrap().agent.state == state {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(
        waited.is_ok(),
        "expected {state:?}, observed {:?}",
        s.snapshot(id).await.unwrap().agent.state
    );
}
async fn calls(f: &Fixture, n: usize) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if f.requests.lock().unwrap().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
async fn start(
    s: &Store,
    r: &str,
    f: Arc<Fixture>,
    limits: WorkerLimits,
) -> (NativePolicy, Runtime) {
    let p = s
        .native_policy(
            r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    s.configure_worker_limits(&p, limits).await.unwrap();
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        f,
        RuntimeConfig {
            max_workers: 4,
            poll_interval: Duration::from_millis(2),
        },
        p.clone(),
        Arc::new(Host),
    )
    .await
    .unwrap();
    p.activate();
    (p, rt)
}
async fn last_result(s: &Store, r: &str) -> Value {
    let snap = s.snapshot(r).await.unwrap();
    let result: ToolResult = serde_json::from_str(
        &snap
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "tool_result")
            .unwrap()
            .content,
    )
    .unwrap();
    serde_json::from_str(&result.text).unwrap()
}

#[tokio::test]
async fn delayed_child_foreground_conversation_and_await_are_not_parked_and_mail_is_ordered() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let gate = Arc::new(Semaphore::new(0));
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"slow","prompt":"work"}]}),
        ),
    );
    f.push(
        "slow",
        Action {
            gate: Some(gate.clone()),
            ..Action::reply("slow child result")
        },
    );
    send(&s, &r, "work please").await;
    let (_, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await;
    calls(&f, 3).await;
    wait(&s, &r, AgentState::Idle).await;
    let c = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.parent_id.is_some())
        .unwrap()
        .id;
    wait(&s, &c, AgentState::Running).await;
    f.push(
        "emissary",
        Action::call("await_agent", json!({"child_id":c})),
    );
    let foreground_gate = Arc::new(Semaphore::new(0));
    f.push(
        "emissary",
        Action {
            gate: Some(foreground_gate.clone()),
            ..Action::reply("foreground answer")
        },
    );
    send(&s, &r, "are you there?").await;
    calls(&f, 5).await;
    wait(&s, &r, AgentState::Running).await;
    assert_eq!(last_result(&s, &r).await["status"], "pending");
    gate.add_permits(1);
    wait(&s, &c, AgentState::Idle).await;
    let before = s.snapshot(&r).await.unwrap();
    assert!(
        !before
            .messages
            .iter()
            .any(|m| m.content.contains("slow child result"))
    );
    assert!(
        before
            .mailbox
            .iter()
            .any(|m| m.source_id.as_deref() == Some(&c))
    );
    foreground_gate.add_permits(1);
    wait(&s, &r, AgentState::Idle).await;
    send(&s, &r, "next boundary").await;
    wait(&s, &r, AgentState::Idle).await;
    let messages = s.snapshot(&r).await.unwrap().messages;
    assert!(
        messages
            .iter()
            .position(|m| m.content == "foreground answer")
            .unwrap()
            < messages
                .iter()
                .position(|m| m.content.contains("slow child result"))
                .unwrap()
    );
    assert!(
        messages
            .iter()
            .find(|m| m.content.contains("slow child result"))
            .unwrap()
            .content
            .contains("task_epoch")
    );
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn queued_worker_input_does_not_report_task_completion_between_turns() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let first = Arc::new(Semaphore::new(0));
    let final_turn = Arc::new(Semaphore::new(0));
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"worker","prompt":"work"}]}),
        ),
    );
    for (gate, text) in [
        (first.clone(), "intermediate reply"),
        (final_turn.clone(), "final reply"),
    ] {
        f.push(
            "worker",
            Action {
                gate: Some(gate),
                ..Action::reply(text)
            },
        );
    }
    send(&s, &r, "delegate").await;
    let (_, rt) = start(&s, &r, f.clone(), WorkerLimits::default()).await;
    calls(&f, 3).await;
    wait(&s, &r, AgentState::Idle).await;
    let c = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "worker")
        .unwrap()
        .id;
    let assignment = s.task_record(&c).await.unwrap().unwrap();
    let first_run = s
        .invocations(&c, 0, 10)
        .await
        .unwrap()
        .last()
        .unwrap()
        .intent
        .run_id
        .clone();
    send(&s, &c, "queued owner follow-up").await;
    first.add_permits(1);
    calls(&f, 4).await;
    let continuation = s.snapshot(&c).await.unwrap();
    assert_eq!(continuation.agent.state, AgentState::Running);
    let final_run = s
        .invocations(&c, 0, 10)
        .await
        .unwrap()
        .last()
        .unwrap()
        .intent
        .run_id
        .clone();
    assert_ne!(first_run, final_run);
    let before = s.snapshot(&r).await.unwrap();
    assert!(
        before
            .mailbox
            .iter()
            .all(|m| !matches!(m.kind.as_str(), "task_result" | "child_completed")),
        "an intermediate worker turn emitted completion mail"
    );
    assert!(
        !before
            .messages
            .iter()
            .any(|m| m.content.contains("intermediate reply"))
    );
    let events = s.events(0, 1000).await.unwrap();
    assert!(
        !events.iter().any(
            |e| e.agent_id == r && matches!(e.kind.as_str(), "task_result" | "child_completed")
        )
    );
    final_turn.add_permits(1);
    wait(&s, &c, AgentState::Idle).await;
    let after = s.snapshot(&r).await.unwrap();
    let notices = after
        .mailbox
        .iter()
        .filter(|m| matches!(m.kind.as_str(), "task_result" | "child_completed"))
        .collect::<Vec<_>>();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, "task_result");
    assert_eq!(notices[0].source_id.as_deref(), Some(c.as_str()));
    let notice: Value = serde_json::from_str(&notices[0].content).unwrap();
    assert_eq!(notice["child_id"], c);
    assert_eq!(notice["run_id"], final_run);
    assert_eq!(notice["task_epoch"], assignment.task_epoch);
    assert_eq!(notice["task_attempt"], assignment.task_attempt);
    assert_eq!(notice["generation"], continuation.agent.generation);
    assert_eq!(
        notice["assignment"],
        serde_json::to_value(&assignment).unwrap()
    );
    assert_eq!(notice["status"], "completed");
    assert_eq!(notice["text"], "final reply");
    send(&s, &r, "consume terminal observation").await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(
        s.snapshot(&r)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.content == notices[0].content)
            .count(),
        1
    );
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_character_worker_notice_fits_serialized_budget_and_next_foreground_context() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let output = "\u{1}".repeat(2048);
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"worker","prompt":"work"}]}),
        ),
    );
    f.push("worker", Action::reply(output.clone()));
    send(&s, &r, "delegate").await;
    let (_, rt) = start(&s, &r, f.clone(), WorkerLimits::default()).await;
    wait(&s, &r, AgentState::Idle).await;
    let c = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "worker")
        .unwrap()
        .id;
    wait(&s, &c, AgentState::Idle).await;
    let assignment = s.task_record(&c).await.unwrap().unwrap();
    let snapshot = s.snapshot(&r).await.unwrap();
    let mail = snapshot
        .mailbox
        .iter()
        .find(|m| m.kind == "task_result")
        .unwrap();
    assert!(
        mail.content.len() <= MAX_ORDINARY_MESSAGE_BYTES,
        "complete serialized notice was {} bytes",
        mail.content.len()
    );
    assert!(
        mail.content.len() + 6 > MAX_ORDINARY_MESSAGE_BYTES,
        "the excerpt must account for the exact JSON wrapper/IDs, not use a guessed text cap"
    );
    let notice: Value = serde_json::from_str(&mail.content).unwrap();
    assert_eq!(notice["child_id"], c);
    assert_eq!(notice["status"], "completed");
    assert_eq!(notice["task_epoch"], assignment.task_epoch);
    assert_eq!(notice["task_attempt"], assignment.task_attempt);
    assert_eq!(
        notice["assignment"],
        serde_json::to_value(&assignment).unwrap()
    );
    let excerpt = notice["text"].as_str().unwrap();
    assert!(excerpt.ends_with("\n[worker output omitted; inspect worker transcript]"));
    assert!(excerpt.starts_with('\u{1}'));
    assert_eq!(
        s.snapshot(&c)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content,
        output,
        "worker evidence must not be replaced by the notification excerpt"
    );
    // Exact run/generation are those of the accepted worker outcome, not its
    // assigning foreground turn. The durable result remains queryable as well.
    let invocation = s.invocations(&c, 0, 10).await.unwrap().remove(0);
    assert_eq!(invocation.state, InvocationState::Succeeded);
    assert_eq!(notice["run_id"], invocation.intent.run_id);
    assert_eq!(notice["generation"], invocation.intent.generation);
    f.push(
        "emissary",
        Action::call("task_status", json!({"worker_id":c})),
    );
    f.push("emissary", Action::reply("normal foreground response"));
    send(&s, &r, "inspect recorded outcome").await;
    wait(&s, &r, AgentState::Idle).await;
    let status = last_result(&s, &r).await;
    assert_eq!(status["tasks"][0]["result"]["status"], "completed");
    assert_eq!(status["tasks"][0]["result"]["run_id"], notice["run_id"]);
    assert!(status["tasks"][0]["result"]["text_omitted"].is_string());
    assert_eq!(
        s.snapshot(&r)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content,
        "normal foreground response"
    );
    {
        let requests = f.requests.lock().unwrap();
        let final_request = requests.iter().rev().find(|q| q.agent_id == r).unwrap();
        assert!(valid_context(&final_request.context));
        let notice_index = final_request
            .context
            .iter()
            .position(|m| m.text.ends_with(&mail.content))
            .unwrap();
        let call_index = final_request
            .context
            .iter()
            .rposition(|m| m.role == ContextRole::AssistantCalls)
            .unwrap();
        assert!(notice_index < call_index);
        assert_eq!(
            final_request.context[call_index + 1].role,
            ContextRole::ToolResult
        );
        let response: ProviderResponse =
            serde_json::from_str(&final_request.context[call_index].text).unwrap();
        let result: ToolResult =
            serde_json::from_str(&final_request.context[call_index + 1].text).unwrap();
        assert_eq!(response.tool_calls[0].id, result.call_id);
    }
    rt.shutdown().await.unwrap();
}

fn control_pair(request: &ProviderRequest, call_id: &str) -> (ProposedToolCall, ToolResult) {
    let (index, call) = request
        .context
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == ContextRole::AssistantCalls)
        .find_map(|(index, message)| {
            let response = serde_json::from_str::<ProviderResponse>(&message.text).ok()?;
            let call = response
                .tool_calls
                .into_iter()
                .find(|call| call.id == call_id)?;
            Some((index, call))
        })
        .expect("provider context must retain the complete assistant call");
    let result_message = request.context.get(index + 1).unwrap();
    assert_eq!(result_message.role, ContextRole::ToolResult);
    let result: ToolResult = serde_json::from_str(&result_message.text).unwrap();
    assert_eq!(result.call_id, call_id);
    (call, result)
}

/// Require the real next provider request, not only a helper's length check.
fn assert_next_control_context(f: &Fixture, agent: &str, call_id: &str) -> ToolResult {
    let requests = f.requests.lock().unwrap();
    let request = requests.iter().rev().find(|r| r.agent_id == agent).unwrap();
    assert!(valid_context(&request.context));
    assert!(request.context.iter().map(|m| m.text.len()).sum::<usize>() <= MAX_CONTEXT_BYTES);
    let message = request
        .context
        .iter()
        .rev()
        .find(|m| m.role == ContextRole::ToolResult)
        .unwrap();
    assert!(message.text.len() <= MAX_ORDINARY_MESSAGE_BYTES);
    let result: ToolResult = serde_json::from_str(&message.text).unwrap();
    assert_eq!(result.call_id, call_id);
    assert_eq!(
        serde_json::to_vec(&result).unwrap().len(),
        message.text.len()
    );
    result
}

#[tokio::test]
async fn escaped_completed_await_is_bounded_and_foreground_replies_with_original_worker_evidence() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let output = "\u{1}".repeat(2048);
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"worker","prompt":"work"}]}),
        ),
    );
    f.push("worker", Action::reply(output.clone()));
    send(&s, &r, "delegate").await;
    let (_, rt) = start(&s, &r, f.clone(), WorkerLimits::default()).await;
    wait(&s, &r, AgentState::Idle).await;
    let worker = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "worker")
        .unwrap();
    wait(&s, &worker.id, AgentState::Idle).await;
    let assignment = s.task_record(&worker.id).await.unwrap().unwrap();
    let invocation = s.invocations(&worker.id, 0, 10).await.unwrap().remove(0);
    let call_id = "\\".repeat(128);
    let original = json!({"child_id":worker.id,"task_epoch":assignment.task_epoch,"task_attempt":assignment.task_attempt,"run_id":invocation.intent.run_id,"generation":invocation.intent.generation,"status":"completed","text":output});
    let old_wire = serde_json::to_string(&ToolResult {
        call_id: call_id.clone(),
        text: original.to_string(),
    })
    .unwrap();
    assert!(
        old_wire.len() > MAX_ORDINARY_MESSAGE_BYTES,
        "counterfactual old await must exceed the real wire cap"
    );
    f.push(
        "emissary",
        Action {
            call_id: Some(call_id.clone()),
            ..Action::call("await_agent", json!({"child_id":worker.id}))
        },
    );
    f.push(
        "emissary",
        Action::reply("normal foreground response after await"),
    );
    send(&s, &r, "await completed task").await;
    wait(&s, &r, AgentState::Idle).await;
    let bounded = assert_next_control_context(&f, &r, &call_id);
    let value: Value = serde_json::from_str(&bounded.text).unwrap();
    let excerpt = value["text"].as_str().unwrap();
    assert!(excerpt.starts_with('\u{1}'));
    assert!(excerpt.ends_with("\n[worker output omitted; inspect worker transcript]"));
    let mut metadata = value.clone();
    metadata["text"] = json!(output);
    assert_eq!(metadata, original);
    let snap = s.snapshot(&r).await.unwrap();
    assert_eq!(
        snap.messages.last().unwrap().content,
        "normal foreground response after await"
    );
    assert_eq!(
        s.snapshot(&worker.id)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content,
        output
    );
    assert_eq!(
        s.task_record(&worker.id).await.unwrap().unwrap(),
        assignment
    );
    // An identical call identity replays the already-bounded receipt, not a new
    // task observation/effect; it must still pair and reach the provider.
    f.push(
        "emissary",
        Action {
            call_id: Some(call_id.clone()),
            ..Action::call("await_agent", json!({"child_id":worker.id}))
        },
    );
    send(&s, &r, "replay identical inspection receipt").await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(assert_next_control_context(&f, &r, &call_id), bounded);
    // A fresh inspection is a new excerpt of the unchanged immutable result.
    let second_id = "await-second";
    f.push("emissary", Action {call_id:Some(second_id.into()), ..Action::call("await_agent", json!({"child_id":worker.id,"task_epoch":assignment.task_epoch,"task_attempt":assignment.task_attempt}))});
    send(&s, &r, "inspect exact attempt again").await;
    wait(&s, &r, AgentState::Idle).await;
    let second = assert_next_control_context(&f, &r, second_id);
    let second: Value = serde_json::from_str(&second.text).unwrap();
    let second_prefix = second["text"]
        .as_str()
        .unwrap()
        .strip_suffix("\n[worker output omitted; inspect worker transcript]")
        .unwrap();
    assert!(
        second_prefix.len()
            >= excerpt
                .strip_suffix("\n[worker output omitted; inspect worker transcript]")
                .unwrap()
                .len()
    );
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn request_input_validates_questions_before_projection_and_keeps_foreground_available() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let nul_arguments = json!({"question":"\0"});
    let oversized_question = "q".repeat(4097);
    let oversized_arguments = json!({"question":oversized_question});
    let quoted_unicode_question = "What does \"東京\" mean? 🧪";
    let quoted_unicode_arguments = json!({"question":quoted_unicode_question});
    f.push(
        "emissary",
        Action {
            call_id: Some("invalid-nul".into()),
            ..Action::call("request_input", nul_arguments.clone())
        },
    );
    f.push(
        "emissary",
        Action::reply("normal reply after NUL rejection"),
    );
    f.push(
        "emissary",
        Action {
            call_id: Some("invalid-over-limit".into()),
            ..Action::call("request_input", oversized_arguments.clone())
        },
    );
    f.push(
        "emissary",
        Action::reply("normal reply after size rejection"),
    );
    f.push(
        "emissary",
        Action {
            call_id: Some("valid-quoted-unicode".into()),
            ..Action::call("request_input", quoted_unicode_arguments.clone())
        },
    );
    f.push(
        "emissary",
        Action::reply("normal foreground reply after owner answer"),
    );
    send(&s, &r, "ask with NUL proposal").await;
    let (_, rt) = start(&s, &r, f.clone(), WorkerLimits::default()).await;

    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(last_result(&s, &r).await["error"], "invalid_arguments");
    let after_nul = s.snapshot(&r).await.unwrap();
    assert!(
        after_nul
            .messages
            .iter()
            .all(|message| !message.content.contains('\0'))
    );
    assert_eq!(
        f.requests.lock().unwrap().len(),
        2,
        "a subsequent provider request must run after invalid input"
    );
    assert_eq!(
        after_nul.messages.last().unwrap().content,
        "normal reply after NUL rejection"
    );
    let nul_request = f.requests.lock().unwrap().last().unwrap().clone();
    let nul_pair = control_pair(&nul_request, "invalid-nul");
    assert_eq!(
        nul_pair.0,
        ProposedToolCall {
            id: "invalid-nul".into(),
            name: "request_input".into(),
            arguments_json: nul_arguments.to_string(),
        }
    );
    assert_eq!(
        nul_pair.1.text.parse::<Value>().unwrap()["error"],
        "invalid_arguments"
    );
    assert_eq!(
        nul_request
            .context
            .iter()
            .find(|message| message.role == ContextRole::Assistant && message.text.contains('\0')),
        None,
        "the rejected NUL question must not be projected as an assistant message"
    );

    send(&s, &r, "ask with over-limit proposal").await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(last_result(&s, &r).await["error"], "invalid_arguments");
    let after_oversized = s.snapshot(&r).await.unwrap();
    assert!(
        !after_oversized
            .messages
            .iter()
            .any(|message| message.role == "assistant" && message.content == oversized_question)
    );
    assert_eq!(f.requests.lock().unwrap().len(), 4);
    assert_eq!(
        after_oversized.messages.last().unwrap().content,
        "normal reply after size rejection"
    );
    let oversized_request = f.requests.lock().unwrap().last().unwrap().clone();
    let oversized_pair = control_pair(&oversized_request, "invalid-over-limit");
    assert_eq!(
        oversized_pair.0,
        ProposedToolCall {
            id: "invalid-over-limit".into(),
            name: "request_input".into(),
            arguments_json: oversized_arguments.to_string(),
        }
    );
    assert_eq!(
        oversized_pair.1.text.parse::<Value>().unwrap()["error"],
        "invalid_arguments"
    );

    send(&s, &r, "ask with quoted Unicode question").await;
    wait(&s, &r, AgentState::WaitingInput).await;
    let waiting = s.snapshot(&r).await.unwrap();
    assert!(waiting.messages.iter().any(|message| {
        message.role == "assistant" && message.content == quoted_unicode_question
    }));
    send(&s, &r, "owner answer").await;
    wait(&s, &r, AgentState::Idle).await;
    let valid_request = f.requests.lock().unwrap().last().unwrap().clone();
    let valid_pair = control_pair(&valid_request, "valid-quoted-unicode");
    assert_eq!(
        valid_pair.0,
        ProposedToolCall {
            id: "valid-quoted-unicode".into(),
            name: "request_input".into(),
            arguments_json: quoted_unicode_arguments.to_string(),
        }
    );
    assert_eq!(
        valid_pair.1.text.parse::<Value>().unwrap()["status"],
        "answered"
    );
    assert_eq!(
        s.snapshot(&r)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content,
        "normal foreground reply after owner answer"
    );
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn escaped_owner_answer_is_bounded_and_full_input_keeps_order_and_provenance() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let call_id = "\\".repeat(128);
    f.push(
        "emissary",
        Action {
            call_id: Some(call_id.clone()),
            ..Action::call("request_input", json!({"question":"answer?"}))
        },
    );
    send(&s, &r, "ask").await;
    let (_, rt) = start(&s, &r, f.clone(), WorkerLimits::default()).await;
    wait(&s, &r, AgentState::WaitingInput).await;
    s.execute(
        "queued-steering",
        Command::Steer {
            target_id: r.clone(),
            text: "older queued steering".into(),
        },
    )
    .await
    .unwrap();
    let answer = "\u{1}".repeat(4096);
    f.push(
        "emissary",
        Action::reply("normal foreground response after answer"),
    );
    send(&s, &r, &answer).await;
    wait(&s, &r, AgentState::Idle).await;
    let result = assert_next_control_context(&f, &r, &call_id);
    let result: Value = serde_json::from_str(&result.text).unwrap();
    assert_eq!(result["status"], "answered");
    assert!(result["text"].as_str().unwrap().ends_with(
        "[owner answer excerpt omitted; inspect input_answer mail for the full answer]"
    ));
    let snap = s.snapshot(&r).await.unwrap();
    let pair = snap
        .messages
        .iter()
        .position(|m| m.role == "tool_result")
        .unwrap();
    assert_eq!(snap.messages[pair + 1].content, "older queued steering");
    assert_eq!(snap.messages[pair + 2].content, answer);
    assert_eq!(snap.messages[pair + 2].role, "user");
    assert_eq!(
        snap.messages.last().unwrap().content,
        "normal foreground response after answer"
    );
    let mail = f
        .mail
        .lock()
        .unwrap()
        .iter()
        .find(|m| m.kind == "input_answer")
        .unwrap()
        .clone();
    assert_eq!(mail.source_id, None);
    assert_eq!(mail.target_id, r);
    assert_eq!(mail.content, answer);
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn capacity_coalesces_denial_is_recoverable_and_user_only_increase_has_finite_ceiling() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let batch = json!({"tasks":[{"name":"a","prompt":"a"},{"name":"b","prompt":"b"}]});
    f.push("emissary", Action::call("delegate_task", batch.clone()));
    send(&s, &r, "batch").await;
    let (p, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await;
    wait(&s, &r, AgentState::Idle).await;
    let pending = s.capacity_requests(&p).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].requested,
        WorkerLimits {
            concurrent: 2,
            fanout: 2
        }
    );
    assert_eq!(s.agents().await.unwrap().len(), 1);
    for index in 0..3 {
        f.push("emissary", Action::call("delegate_task", batch.clone()));
        send(&s, &r, &format!("retry-{index}")).await;
        wait(&s, &r, AgentState::Idle).await;
    }
    assert_eq!(s.capacity_requests(&p).await.unwrap().len(), 1);
    s.resolve_capacity(&p, pending[0].id, false).await.unwrap();
    wait(&s, &r, AgentState::Idle).await;
    f.push("emissary", Action::call("delegate_task", batch));
    send(&s, &r, "retry denied").await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(last_result(&s, &r).await["decision"], "denied");
    assert_eq!(s.capacity_requests(&p).await.unwrap().len(), 1);
    f.push(
        "emissary",
        Action::call(
            "consult_advisor",
            json!({"name":"advisor","prompt":"inspect","limits":{"concurrent":32}}),
        ),
    );
    send(&s, &r, "models cannot set limits").await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(last_result(&s, &r).await["error"], "invalid_arguments");
    let batch3 = json!({"tasks":[{"name":"c","prompt":"c"},{"name":"d","prompt":"d"},{"name":"e","prompt":"e"}]});
    f.push("emissary", Action::call("delegate_task", batch3.clone()));
    send(&s, &r, "bigger").await;
    wait(&s, &r, AgentState::Idle).await;
    let requests = s.capacity_requests(&p).await.unwrap();
    assert_eq!(requests.len(), 2);
    s.resolve_capacity(&p, requests[1].id, true).await.unwrap();
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(
        s.worker_limits(&p).await.unwrap(),
        WorkerLimits {
            concurrent: 3,
            fanout: 3
        }
    );
    assert!(
        s.configure_worker_limits(
            &p,
            WorkerLimits {
                concurrent: 33,
                fanout: 3
            }
        )
        .await
        .is_err()
    );
    f.push("emissary", Action::call("delegate_task", batch3));
    send(&s, &r, "now assign").await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(
        last_result(&s, &r).await["receipts"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn advisors_have_full_tools_guidance_and_can_consult_and_waiting_releases_slots() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    f.push(
        "emissary",
        Action::call(
            "consult_advisor",
            json!({"name":"advisor","prompt":"research"}),
        ),
    );
    f.push(
        "advisor",
        Action::call("request_input", json!({"question":"clarify?"})),
    );
    send(&s, &r, "research").await;
    let (p, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await;
    wait(&s, &r, AgentState::Idle).await;
    let advisor = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "advisor")
        .unwrap()
        .id;
    wait(&s, &advisor, AgentState::WaitingInput).await;
    {
        let requests = f.requests.lock().unwrap();
        let req = requests.iter().find(|q| q.agent_id == advisor).unwrap();
        assert!(req.tools.iter().any(|t| t.name == "mutate"));
        assert!(req.tools.iter().any(|t| t.name == "consult_advisor"));
        assert!(
            req.context
                .iter()
                .any(|m| m.text.contains("instruction, not enforced isolation"))
        );
    }
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"worker","prompt":"other work"}]}),
        ),
    );
    send(&s, &r, "continue while advisor waits").await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(s.agents().await.unwrap().len(), 3);
    assert!(s.capacity_requests(&p).await.unwrap().is_empty());
    f.push(
        "advisor",
        Action::call(
            "consult_advisor",
            json!({"name":"nested","prompt":"more research"}),
        ),
    );
    send(&s, &advisor, "answer").await;
    wait(&s, &advisor, AgentState::Idle).await;
    assert!(s.agents().await.unwrap().iter().any(|a| a.name == "nested"));
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn reuse_identity_model_and_assignments_survive_paused_reopen_and_session_limits_reset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tasks.db");
    let s = Store::open(&path).await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"worker","prompt":"first"}]}),
        ),
    );
    send(&s, &r, "assign").await;
    let (p, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 2,
            fanout: 2,
        },
    )
    .await;
    wait(&s, &r, AgentState::Idle).await;
    let c = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "worker")
        .unwrap()
        .id;
    wait(&s, &c, AgentState::Idle).await;
    let first = s.task_record(&c).await.unwrap().unwrap();
    assert_eq!(first.origin.agent_id, r);
    assert_eq!(first.origin.role, NativeRole::Emissary);
    assert!(!first.origin.run_id.is_empty());
    s.set_task_input_target(&p, &c).await.unwrap();
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"worker","prompt":"second","worker_id":c}]}),
        ),
    );
    send(&s, &r, "reuse").await;
    wait(&s, &r, AgentState::Idle).await;
    wait(&s, &c, AgentState::Idle).await;
    let second = s.task_record(&c).await.unwrap().unwrap();
    assert_eq!(second.task_epoch, first.task_epoch + 1);
    assert_eq!(second.model, first.model);
    send(&s, &c, "user continuation").await;
    wait(&s, &c, AgentState::Idle).await;
    assert_eq!(s.task_record(&c).await.unwrap().unwrap().model, first.model);
    rt.shutdown().await.unwrap();
    let before = s.task_record(&c).await.unwrap();
    drop(p);
    drop(s);
    let s = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => break s,
                Err(_) => tokio::time::sleep(Duration::from_millis(2)).await,
            }
        }
    })
    .await
    .unwrap();
    let p = s
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(s.task_input_target(&p).await.unwrap(), c);
    assert_eq!(s.worker_limits(&p).await.unwrap(), WorkerLimits::default());
    assert_eq!(s.task_record(&c).await.unwrap(), before);
    assert!(s.capacity_requests(&p).await.unwrap().is_empty());
    send(&s, &c, "ready but paused").await;
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        f.clone(),
        RuntimeConfig::default(),
        p,
        Arc::new(Host),
    )
    .await
    .unwrap();
    let n = f.requests.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.requests.lock().unwrap().len(), n);
    assert_eq!(s.snapshot(&c).await.unwrap().agent.state, AgentState::Ready);
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_worker_ids_and_cross_root_navigation_are_recoverable_not_supervisor_failures() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let (p, rt) = start(&s, &r, f.clone(), WorkerLimits::default()).await;
    for (operation, args, error) in [
        (
            "delegate_task",
            json!({"tasks":[{"name":"bad","prompt":"no","worker_id":"missing"}]}),
            "child_required",
        ),
        (
            "await_agent",
            json!({"child_id":"missing"}),
            "child_required",
        ),
        (
            "message_agent",
            json!({"target_id":"missing","text":"no"}),
            "route_denied",
        ),
    ] {
        f.push("emissary", Action::call(operation, args));
        send(&s, &r, "invalid identity").await;
        wait(&s, &r, AgentState::Idle).await;
        assert_eq!(last_result(&s, &r).await["error"], error);
    }
    let other = s
        .execute(
            "other-root",
            Command::CreateRoot {
                name: "other".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    assert!(s.set_task_input_target(&p, &other).await.is_err());
    assert_eq!(s.task_input_target(&p).await.unwrap(), r);
    send(&s, &r, "still available").await;
    wait(&s, &r, AgentState::Idle).await;
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn saturated_worker_slot_reserves_foreground_and_advisor_overflow_is_concrete_and_recoverable()
 {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let gate = Arc::new(Semaphore::new(0));
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"slow","prompt":"work"}]}),
        ),
    );
    f.push(
        "slow",
        Action {
            gate: Some(gate.clone()),
            ..Action::reply("finished")
        },
    );
    send(&s, &r, "first").await;
    let (p, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await;
    calls(&f, 3).await;
    wait(&s, &r, AgentState::Idle).await;
    f.push(
        "emissary",
        Action::call(
            "consult_advisor",
            json!({"name":"advisor","prompt":"reason"}),
        ),
    );
    send(&s, &r, "help while worker busy").await;
    wait(&s, &r, AgentState::Idle).await;
    let request = s.capacity_requests(&p).await.unwrap().remove(0);
    assert_eq!(
        request.requested,
        WorkerLimits {
            concurrent: 2,
            fanout: 1
        }
    );
    assert_eq!(s.agents().await.unwrap().len(), 2);
    s.resolve_capacity(&p, request.id, false).await.unwrap();
    // User denial wakes a follow-up with provenance-bearing host mail, never
    // automatic replay of a rejected assignment.
    calls(&f, 6).await;
    wait(&s, &r, AgentState::Idle).await;
    assert!(
        f.mail
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.kind == "capacity_decision" && m.source_id.is_none())
    );
    assert_eq!(s.agents().await.unwrap().len(), 2);
    gate.add_permits(1);
    let child = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "slow")
        .unwrap()
        .id;
    wait(&s, &child, AgentState::Idle).await;
    f.push(
        "emissary",
        Action::call(
            "consult_advisor",
            json!({"name":"advisor","prompt":"now sequential"}),
        ),
    );
    send(&s, &r, "use released slot").await;
    wait(&s, &r, AgentState::Idle).await;
    assert!(last_result(&s, &r).await["receipts"].is_array());
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn maximum_fanout_receipts_status_pages_and_old_attempt_provenance_fit_real_provider_context()
{
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    // A full request mailbox must not discard terminal results or prevent owner
    // input from consuming nontriggering result notifications.
    s.set_root_policy(
        &r,
        RootPolicy {
            max_agents: 256,
            max_depth: 16,
            max_pending_mail: 1,
            max_children: 32,
            max_child_turns: 32,
            max_parent_turns: 32,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let batch = (0..32)
        .map(|n| json!({"name":format!("worker-{n}"),"prompt":"work"}))
        .collect::<Vec<_>>();
    f.push(
        "emissary",
        Action::call("delegate_task", json!({"tasks":batch})),
    );
    send(&s, &r, "full batch").await;
    let (_, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 32,
            fanout: 32,
        },
    )
    .await;
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(
        last_result(&s, &r).await["receipts"]
            .as_array()
            .unwrap()
            .len(),
        32
    );
    let workers = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.parent_id.is_some())
        .collect::<Vec<_>>();
    for worker in &workers {
        wait(&s, &worker.id, AgentState::Idle).await;
    }
    let mut offset = 0;
    let mut seen = Vec::new();
    loop {
        // This fixture exercises paging, not automatic compaction (DMI-038).
        // Keep the COMPLETE suffix: explicitly summarize only an immutable
        // assistant-terminated prefix rather than depending on a last-16 window.
        let snapshot = s.snapshot(&r).await.unwrap();
        let end = snapshot
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .unwrap()
            .id;
        let source = s.compaction_source(&r, end).await.unwrap();
        s.compact_context(
            &format!("status-summary-{offset}"),
            source.basis,
            "Prior bounded fixture conversation".into(),
            demi_core::context::SummaryMetadata {
                provenance: "fixture/manual".into(),
                model: None,
                usage: None,
            },
        )
        .await
        .unwrap();
        f.push(
            "emissary",
            Action::call("task_status", json!({"offset":offset})),
        );
        send(&s, &r, "status page").await;
        wait(&s, &r, AgentState::Idle).await;
        let status = last_result(&s, &r).await;
        for task in status["tasks"].as_array().unwrap() {
            seen.push(task["worker_id"].as_str().unwrap().to_owned());
        }
        match status["next_offset"].as_u64() {
            Some(next) => {
                assert!(next > offset);
                offset = next;
            }
            None => break,
        }
    }
    assert_eq!(seen.len(), 32);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 32);
    let worker = &workers[0].id;
    let old = s.task_record(worker).await.unwrap().unwrap();
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"reuse","prompt":"new task","worker_id":worker}]}),
        ),
    );
    send(&s, &r, "reuse").await;
    wait(&s, &r, AgentState::Idle).await;
    wait(&s, worker, AgentState::Idle).await;
    f.push(
        "emissary",
        Action::call(
            "task_status",
            json!({"worker_id":worker,"task_epoch":old.task_epoch,"task_attempt":old.task_attempt}),
        ),
    );
    send(&s, &r, "old task").await;
    wait(&s, &r, AgentState::Idle).await;
    let status = last_result(&s, &r).await;
    let task = &status["tasks"][0];
    assert_eq!(task["assignment"]["origin"]["run_id"], old.origin.run_id);
    assert_eq!(task["result"]["status"], "completed");
    assert_eq!(task["task_epoch"], old.task_epoch);
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_task_controls_obey_the_same_finite_round_budget_as_work_tools() {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    for _ in 0..10 {
        f.push("emissary", Action::call("task_status", json!({})));
    }
    send(&s, &r, "inspect").await;
    let (_, rt) = start(&s, &r, f.clone(), WorkerLimits::default()).await;
    wait(&s, &r, AgentState::NeedsAttention).await;
    assert_eq!(last_result(&s, &r).await["error"], "tool_round_limit");
    assert_eq!(f.requests.lock().unwrap().len(), 9);
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn user_permit_above_runtime_config_really_increases_active_capacity_without_taking_foreground_slot()
 {
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let gate = Arc::new(Semaphore::new(0));
    let tasks = (0..5)
        .map(|n| {
            let name = format!("slow-{n}");
            f.push(
                &name,
                Action {
                    gate: Some(gate.clone()),
                    ..Action::reply("finished")
                },
            );
            json!({"name":name,"prompt":"work"})
        })
        .collect::<Vec<_>>();
    let batch = json!({"tasks":tasks});
    f.push("emissary", Action::call("delegate_task", batch.clone()));
    send(&s, &r, "request five").await;
    let (p, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await;
    wait(&s, &r, AgentState::Idle).await;
    let request = s.capacity_requests(&p).await.unwrap().remove(0);
    assert_eq!(
        request.requested,
        WorkerLimits {
            concurrent: 5,
            fanout: 5
        }
    );
    s.resolve_capacity(&p, request.id, true).await.unwrap();
    wait(&s, &r, AgentState::Idle).await;
    assert_eq!(s.agents().await.unwrap().len(), 1);
    f.push("emissary", Action::call("delegate_task", batch));
    send(&s, &r, "new assignment after permission").await;
    calls(&f, 10).await;
    wait(&s, &r, AgentState::Idle).await;
    let workers = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.parent_id.is_some())
        .collect::<Vec<_>>();
    assert_eq!(workers.len(), 5);
    assert!(workers.iter().all(|a| a.state == AgentState::Running));
    send(&s, &r, "still conversationally available").await;
    wait(&s, &r, AgentState::Idle).await;
    gate.add_permits(5);
    for worker in workers {
        wait(&s, &worker.id, AgentState::Idle).await;
    }
    rt.shutdown().await.unwrap();
}

struct CancelBeforeReturn {
    inner: Arc<Fixture>,
    store: Store,
}
#[async_trait]
impl Provider for CancelBeforeReturn {
    fn selection(&self) -> Option<ProviderSelection> {
        self.inner.selection()
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let id = work.agent.id.clone();
        let result = self.inner.turn_request(work, request, progress).await;
        // Deterministically race the real finalizer: cancellation commits before
        // this successful, already-generated delegation proposal reaches join.
        self.store
            .execute("cancel-before-return", Command::Cancel { target_id: id })
            .await
            .unwrap();
        result
    }
}

#[tokio::test]
async fn successful_late_delegation_proposal_cannot_create_children_or_pair_after_generation_fence()
{
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    f.push(
        "emissary",
        Action::call(
            "delegate_task",
            json!({"tasks":[{"name":"must-not-exist","prompt":"stale"}]}),
        ),
    );
    send(&s, &r, "start").await;
    let p = s
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        Arc::new(CancelBeforeReturn {
            inner: f,
            store: s.clone(),
        }),
        RuntimeConfig::default(),
        p.clone(),
        Arc::new(Host),
    )
    .await
    .unwrap();
    p.activate();
    wait(&s, &r, AgentState::Cancelled).await;
    rt.shutdown().await.unwrap();
    assert_eq!(s.agents().await.unwrap().len(), 1);
    let snapshot = s.snapshot(&r).await.unwrap();
    assert_eq!(snapshot.agent.generation, 1);
    assert!(
        !snapshot
            .messages
            .iter()
            .any(|m| m.role == "assistant_calls" || m.role == "tool_result")
    );
    let ledger = s.invocations(&r, 0, 10).await.unwrap();
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].state, InvocationState::Unknown);
}

#[tokio::test]
async fn late_capacity_decision_does_not_activate_another_task_and_request_ids_survive_session_reset()
 {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("capacity.db");
    let s = Store::open(&path).await.unwrap();
    let r = root(&s).await;
    let f = Fixture::new();
    let batch = json!({"tasks":[{"name":"a","prompt":"a"},{"name":"b","prompt":"b"}]});
    f.push("emissary", Action::call("delegate_task", batch.clone()));
    send(&s, &r, "request").await;
    let (p, rt) = start(
        &s,
        &r,
        f.clone(),
        WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await;
    wait(&s, &r, AgentState::Idle).await;
    let old = s.capacity_requests(&p).await.unwrap().remove(0).id;
    send(&s, &r, "a distinct later task").await;
    wait(&s, &r, AgentState::Idle).await;
    let calls_before = f.requests.lock().unwrap().len();
    s.resolve_capacity(&p, old, true).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(s.snapshot(&r).await.unwrap().agent.state, AgentState::Idle);
    assert_eq!(f.requests.lock().unwrap().len(), calls_before);
    let snapshot = s.snapshot(&r).await.unwrap();
    let decision = snapshot
        .mailbox
        .iter()
        .find(|m| m.kind == "capacity_decision")
        .unwrap();
    let value: Value = serde_json::from_str(&decision.content).unwrap();
    assert_eq!(value["origin"]["task_epoch"], 1);
    assert!(!value["origin"]["run_id"].as_str().unwrap().is_empty());
    rt.shutdown().await.unwrap();
    drop(p);
    drop(s);
    let s = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match Store::open(&path).await {
                Ok(store) => break store,
                Err(error) => {
                    assert!(error.chain().any(|cause| matches!(
                        cause.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    )));
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }
    })
    .await
    .unwrap();
    let fresh = s
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        s.worker_limits(&fresh).await.unwrap(),
        WorkerLimits::default()
    );
    drop(fresh);
    f.push("emissary", Action::call("delegate_task", batch));
    send(&s, &r, "new session request").await;
    let (p, rt) = start(
        &s,
        &r,
        f,
        WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await;
    wait(&s, &r, AgentState::Idle).await;
    assert!(s.capacity_requests(&p).await.unwrap()[0].id > old);
    assert!(s.resolve_capacity(&p, old, true).await.is_err());
    rt.shutdown().await.unwrap();
}
