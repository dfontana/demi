use async_trait::async_trait;
use demi_core::{
    AgentState, Command, ProposedToolCall, Provider, ProviderFailure, ProviderProgress,
    ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store, TurnOutcome,
    TurnResult, Work,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, broadcast},
    time::{sleep, timeout},
};

struct Controlled {
    waiting_root: String,
    child: String,
    child_release: Arc<Notify>,
}
#[async_trait]
impl Provider for Controlled {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "openai".into(),
            model: "fixture".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!("typed fixture only")
    }
    async fn turn_typed(
        &self,
        work: Work,
        _: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        if work.agent.id == self.child {
            self.child_release.notified().await;
            return Ok(TurnResult {
                outcome: TurnOutcome::Reply("child done".into()),
                response: Some(reply("child done", vec![])),
            });
        }
        if work.agent.id == self.waiting_root {
            if work.messages.iter().any(|m| m.role == "tool_result") {
                return Ok(TurnResult {
                    outcome: TurnOutcome::Reply("parent resumed".into()),
                    response: Some(reply("parent resumed", vec![])),
                });
            }
            let response = reply(
                "waiting",
                vec![ProposedToolCall {
                    id: "await-1".into(),
                    name: "await_agent".into(),
                    arguments_json: serde_json::json!({"child_id":self.child}).to_string(),
                }],
            );
            return Ok(TurnResult {
                outcome: TurnOutcome::Reply("waiting".into()),
                response: Some(response),
            });
        }
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("other root done".into()),
            response: Some(reply("other root done", vec![])),
        })
    }
}
fn reply(text: &str, tool_calls: Vec<ProposedToolCall>) -> ProviderResponse {
    ProviderResponse {
        text: text.into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls,
    }
}
async fn state(db: &Store, id: &str, wanted: AgentState) {
    timeout(Duration::from_secs(3), async {
        loop {
            if db.snapshot(id).await.unwrap().agent.state == wanted {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn parked_parent_releases_root_worker_while_child_is_still_running() {
    let db = Store::memory().await.unwrap();
    let first = db
        .execute(
            "root1",
            Command::CreateRoot {
                name: "root1".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let child = db
        .execute(
            "child",
            Command::Spawn {
                parent_id: first.clone(),
                name: "child".into(),
                prompt: "slow".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let second = db
        .execute(
            "root2",
            Command::CreateRoot {
                name: "root2".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    db.execute(
        "root1-send",
        Command::Send {
            target_id: first.clone(),
            source_id: None,
            text: "wait".into(),
        },
    )
    .await
    .unwrap();
    db.execute(
        "root2-send",
        Command::Send {
            target_id: second.clone(),
            source_id: None,
            text: "progress".into(),
        },
    )
    .await
    .unwrap();
    let release = Arc::new(Notify::new());
    let runtime = Runtime::start(
        db.clone(),
        Arc::new(Controlled {
            waiting_root: first.clone(),
            child: child.clone(),
            child_release: Arc::clone(&release),
        }),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(5),
        },
    )
    .await
    .unwrap();
    state(&db, &first, AgentState::WaitingChild).await;
    state(&db, &child, AgentState::Running).await;
    state(&db, &second, AgentState::Idle).await;
    assert_eq!(
        db.snapshot(&first).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    release.notify_one();
    state(&db, &child, AgentState::Idle).await;
    state(&db, &first, AgentState::Idle).await;
    assert_eq!(db.invocations(&first, 0, 10).await.unwrap().len(), 2);
    assert_eq!(
        db.snapshot(&first)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.content == "parent resumed")
            .count(),
        1
    );
    sleep(Duration::from_millis(40)).await;
    assert_eq!(
        db.invocations(&first, 0, 10).await.unwrap().len(),
        2,
        "ordinary notifications must not create an echo turn"
    );
    runtime.shutdown().await.unwrap();
}
