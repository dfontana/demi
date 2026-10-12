//! Trusted native invocation protocol. No guest/model authorization lives here yet.
use super::*;
use crate::model::{EffectClass, Invocation, InvocationIntent, InvocationState, Resolution};

fn status(state: &str) -> Result<InvocationState> {
    Ok(serde_json::from_value(Value::String(state.to_owned()))?)
}
fn record(r: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, String, String, Option<String>)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}
fn decode(row: (i64, String, String, Option<String>)) -> Result<Invocation> {
    Ok(Invocation {
        sequence: row.0,
        intent: serde_json::from_str(&row.1)?,
        state: status(&row.2)?,
        evidence: row.3,
    })
}
fn lookup(tx: &rusqlite::Connection, id: &str) -> Result<Option<Invocation>> {
    tx.query_row(
        "SELECT seq,intent,state,evidence FROM invocations WHERE id=?1",
        [id],
        record,
    )
    .optional()?
    .map(decode)
    .transpose()
}
fn current(tx: &Transaction<'_>, intent: &InvocationIntent) -> Result<bool> {
    active(tx, &intent.agent_id, &intent.run_id, intent.generation)
}

// Keep the first late observation. In particular, a later provider error cannot
// erase evidence that a successful response was already observed.
fn late_observation(tx: &Transaction<'_>, entry: &Invocation, evidence: &str) -> Result<()> {
    tx.execute(
        "UPDATE invocations SET state='unknown', evidence=coalesce(evidence, ?2) WHERE id=?1 AND state IN ('started','unknown')",
        params![entry.intent.id, evidence],
    )?;
    event(
        tx,
        &entry.intent.agent_id,
        "invocation_late_result",
        json!({"id":entry.intent.id}),
    )?;
    Ok(())
}
fn validate_intent(i: &InvocationIntent) -> Result<()> {
    for (label, value) in [
        ("invocation id", i.id.as_str()),
        ("run id", i.run_id.as_str()),
        ("agent id", i.agent_id.as_str()),
        ("version", i.version.as_str()),
        ("target", i.target.as_str()),
        ("scope", i.scope.as_str()),
        ("policy", i.policy.as_str()),
        ("operation fingerprint", i.operation_fingerprint.as_str()),
    ] {
        bounded(value, 128, label)?;
    }
    if let Some(key) = &i.recipient_key {
        bounded(key, 128, "recipient key")?;
    }
    if let Some(previous) = &i.retry_of {
        bounded(previous, 128, "retry source")?;
    }
    ensure!(
        i.class != EffectClass::RecipientKeyIdempotent || i.recipient_key.is_some(),
        "recipient-key-idempotent effect requires a recipient key"
    );
    Ok(())
}

impl Store {
    /// Trusted host only: commit non-secret intent before any external work.
    /// Same ID and identical content is idempotent; changed content is rejected.
    pub async fn prepare_invocation(&self, intent: InvocationIntent) -> Result<Invocation> {
        validate_intent(&intent)?;
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            ensure!(current(&tx, &intent)?, "stale invocation cannot prepare");
            if let Some(existing) = lookup(&tx, &intent.id)? {
                ensure!(existing.intent == intent, "invocation id reused with different content");
                return Ok(existing);
            }
            if let Some(previous_id) = &intent.retry_of {
                let previous = lookup(&tx, previous_id)?.context("unknown retry source")?;
                ensure!(previous.state == InvocationState::Unknown && previous.intent.agent_id == intent.agent_id
                    && previous.intent.class == intent.class && previous.intent.target == intent.target
                    && previous.intent.scope == intent.scope && previous.intent.version == intent.version
                    && previous.intent.policy == intent.policy
                    && previous.intent.operation_fingerprint == intent.operation_fingerprint,
                    "retry source must be an unresolved matching operation");
                ensure!(intent.class != EffectClass::RecipientKeyIdempotent || previous.intent.recipient_key == intent.recipient_key,
                    "recipient key must survive an idempotent retry");
            }
            if intent.class == EffectClass::RecipientKeyIdempotent {
                // A recipient key identifies ONE effect across agents and runs. Do not
                // permit an unrelated call to reuse it while a start is in flight, or
                // after a known outcome. Only the latest unknown may be retried.
                let previous: Option<String> = tx.query_row(
                    "SELECT id FROM invocations WHERE json_extract(intent,'$.class')='recipient_key_idempotent' AND json_extract(intent,'$.target')=?1 AND json_extract(intent,'$.scope')=?2 AND json_extract(intent,'$.recipient_key')=?3 ORDER BY seq DESC LIMIT 1",
                    params![intent.target, intent.scope, intent.recipient_key], |r| r.get(0)).optional()?;
                if let Some(previous_id) = previous {
                    let old = lookup(&tx, &previous_id)?.context("missing previous recipient key")?;
                    ensure!(old.intent.class == intent.class && old.intent.version == intent.version
                        && old.intent.policy == intent.policy && old.intent.operation_fingerprint == intent.operation_fingerprint,
                        "recipient key cannot be reused for a different operation");
                    match old.state {
                        InvocationState::Unknown => ensure!(intent.retry_of.as_deref() == Some(previous_id.as_str()),
                            "recipient key reuse requires a linked unresolved invocation"),
                        InvocationState::NotStarted | InvocationState::Cancelled => ensure!(intent.retry_of.is_none(),
                            "a proven unstarted invocation does not require retry linkage"),
                        _ => anyhow::bail!("recipient key is already in use or has a known outcome"),
                    }
                } else {
                    ensure!(intent.retry_of.is_none(), "unknown recipient retry source");
                }
            }
            tx.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES (?1,?2,?3,?4,?5,'intent')",
                params![intent.id, intent.run_id, intent.agent_id, intent.generation, serde_json::to_string(&intent)?])?;
            let sequence = tx.last_insert_rowid();
            event(&tx, &intent.agent_id, "invocation_intent", json!({"id":intent.id,"class":intent.class,"run_id":intent.run_id}))?;
            tx.commit()?;
            Ok(Invocation { sequence, intent, state: InvocationState::Intent, evidence: None })
        }).await?
    }

    /// Exactly one caller wins dispatch. False means NO dispatch, never retry implicitly.
    pub async fn start_invocation(&self, id: &str) -> Result<bool> {
        bounded(id, 128, "invocation id")?;
        let id = id.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let entry = lookup(&tx, &id)?.context("unknown invocation")?;
                ensure!(
                    current(&tx, &entry.intent)?,
                    "stale invocation cannot start"
                );
                let won = tx.execute(
                    "UPDATE invocations SET state='started' WHERE id=?1 AND state='intent'",
                    [&id],
                )? == 1;
                if won {
                    event(
                        &tx,
                        &entry.intent.agent_id,
                        "invocation_started",
                        json!({"id":id}),
                    )?;
                }
                tx.commit()?;
                Ok(won)
            })
            .await?
    }

    /// Commit result and transcript/mail/FTS together. A late successful effect is
    /// retained as unresolved evidence, NOT attributed to a cancelled run.
    pub async fn finish_invocation(
        &self,
        id: &str,
        text: &str,
        waiting_input: bool,
    ) -> Result<bool> {
        bounded(id, 128, "invocation id")?;
        bounded(text, 65536, "reply")?;
        let (id, text) = (id.to_owned(), text.to_owned());
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let entry = lookup(&tx, &id)?.context("unknown invocation")?;
            if matches!(entry.state, InvocationState::Succeeded | InvocationState::Failed | InvocationState::NotStarted | InvocationState::Cancelled) {
                return Ok(false); // Never revise an operator's resolution with a late response.
            }
            ensure!(entry.state == InvocationState::Started || entry.state == InvocationState::Unknown,
                "invocation was not dispatched");
            if !current(&tx, &entry.intent)? {
                late_observation(&tx, &entry, "late successful response observed after fence; external outcome may have occurred")?;
                tx.commit()?;
                return Ok(false);
            }
            ensure!(entry.state == InvocationState::Started, "unknown invocation cannot complete a run");
            let outstanding: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM invocations WHERE run_id=?1 AND id<>?2 AND state IN ('intent','started'))", params![entry.intent.run_id, id], |r| r.get(0))?;
            ensure!(!outstanding, "another invocation is still outstanding for this run");
            tx.execute("UPDATE invocations SET state='succeeded' WHERE id=?1", [&id])?;
            finish_tx(&tx, &entry.intent.agent_id, &entry.intent.run_id, &text, waiting_input)?;
            event(&tx, &entry.intent.agent_id, "invocation_succeeded", json!({"id":id}))?;
            tx.commit()?;
            Ok(true)
        }).await?
    }

    /// Record a successful intermediate effect without ending the agent run. The
    /// caller can prepare another invocation in the same run; only a final provider
    /// reply should use `finish_invocation` to commit transcript and close the turn.
    pub async fn complete_invocation(&self, id: &str) -> Result<bool> {
        bounded(id, 128, "invocation id")?;
        let id = id.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let entry = lookup(&tx, &id)?.context("unknown invocation")?;
                if matches!(
                    entry.state,
                    InvocationState::Succeeded
                        | InvocationState::Failed
                        | InvocationState::NotStarted
                        | InvocationState::Cancelled
                ) {
                    return Ok(false);
                }
                ensure!(
                    entry.state == InvocationState::Started
                        || entry.state == InvocationState::Unknown,
                    "invocation was not dispatched"
                );
                if !current(&tx, &entry.intent)? {
                    late_observation(
                        &tx,
                        &entry,
                        "late successful intermediate effect observed after fence",
                    )?;
                    tx.commit()?;
                    return Ok(false);
                }
                ensure!(
                    entry.state == InvocationState::Started,
                    "unknown invocation cannot complete a run"
                );
                tx.execute(
                    "UPDATE invocations SET state='succeeded' WHERE id=?1",
                    [&id],
                )?;
                event(
                    &tx,
                    &entry.intent.agent_id,
                    "invocation_succeeded",
                    json!({"id":id,"intermediate":true}),
                )?;
                tx.commit()?;
                Ok(true)
            })
            .await?
    }

    /// Provider/tool returned an error. Even an error can follow an external effect;
    /// leave its outcome unknown, including after a fence.
    pub async fn fail_invocation(&self, id: &str, reason: &str) -> Result<bool> {
        bounded(id, 128, "invocation id")?;
        bounded(reason, 65536, "reason")?;
        let (id, reason) = (id.to_owned(), reason.to_owned());
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let entry = lookup(&tx, &id)?.context("unknown invocation")?;
            if matches!(entry.state, InvocationState::Succeeded | InvocationState::Failed | InvocationState::NotStarted | InvocationState::Cancelled) {
                return Ok(false); // Operator resolution is final, even for a late error.
            }
            ensure!(entry.state == InvocationState::Started || entry.state == InvocationState::Unknown,
                "invocation was not dispatched");
            if !current(&tx, &entry.intent)? {
                late_observation(&tx, &entry, "late provider error after fence; external outcome uncertain")?;
                tx.commit()?;
                return Ok(false);
            }
            ensure!(entry.state == InvocationState::Started, "unknown invocation cannot fail a run");
            settle_run_invocations(&tx, &entry.intent.agent_id, false)?;
            tx.execute("UPDATE agents SET state='needs_attention', active_run=NULL, generation=generation+1 WHERE id=?1", [&entry.intent.agent_id])?;
            tx.execute("UPDATE runs SET state='interrupted' WHERE id=?1", [&entry.intent.run_id])?;
            event(&tx, &entry.intent.agent_id, "invocation_error", json!({"id":id,"reason":reason,"outcome":"unknown"}))?;
            tx.commit()?;
            Ok(true)
        }).await?
    }

    /// Trusted operator ONLY; evidence cannot come from an untrusted model. A repeated
    /// identical resolution is idempotent; contradictory evidence/outcome is rejected.
    pub async fn reconcile_invocation(
        &self,
        id: &str,
        resolution: Resolution,
        evidence: &str,
    ) -> Result<Invocation> {
        bounded(id, 128, "invocation id")?;
        bounded(evidence, 2048, "operator evidence")?;
        let (id, evidence) = (id.to_owned(), evidence.to_owned());
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let entry = lookup(&tx, &id)?.context("unknown invocation")?;
                let target = match resolution {
                    Resolution::Succeeded => InvocationState::Succeeded,
                    Resolution::Failed => InvocationState::Failed,
                    Resolution::NotStarted => InvocationState::NotStarted,
                };
                if entry.state == target && entry.evidence.as_deref() == Some(evidence.as_str()) {
                    return Ok(entry);
                }
                ensure!(
                    entry.state == InvocationState::Unknown,
                    "conflicting or non-ambiguous reconciliation"
                );
                ensure!(
                    resolution == Resolution::Succeeded
                        || !entry
                            .evidence
                            .as_deref()
                            .is_some_and(|e| e.starts_with("late successful")),
                    "a successful late response was observed; cannot assert failure or no dispatch"
                );
                let state = serde_json::to_value(target)?
                    .as_str()
                    .context("invalid state")?
                    .to_owned();
                tx.execute(
                    "UPDATE invocations SET state=?2, evidence=?3 WHERE id=?1",
                    params![id, state, evidence],
                )?;
                event(
                    &tx,
                    &entry.intent.agent_id,
                    "invocation_reconciled",
                    json!({"id":id,"resolution":resolution}),
                )?;
                tx.commit()?;
                Ok(Invocation {
                    state: target,
                    evidence: Some(evidence),
                    ..entry
                })
            })
            .await?
    }

    /// Stable, bounded sequence pages; pass last sequence as `after` (zero for first).
    pub async fn invocations(
        &self,
        agent_id: &str,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Invocation>> {
        bounded(agent_id, 128, "agent id")?;
        self.list_invocations(Some(agent_id.to_owned()), after, limit)
            .await
    }

    /// All unresolved starts, across agents. Intent-only items are inspectable via `invocations`.
    pub async fn unresolved_invocations(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Invocation>> {
        self.list_invocations(None, after, limit).await
    }

    async fn list_invocations(
        &self,
        agent: Option<String>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Invocation>> {
        let limit = capped(limit, 100);
        self.db
            .call_raw(move |db| -> Result<_> {
                let mut stmt = db.prepare(
                    "SELECT seq,intent,state,evidence FROM invocations WHERE seq>?1 AND
                ((?2 IS NULL AND state='unknown') OR agent_id=?2) ORDER BY seq LIMIT ?3",
                )?;
                stmt.query_map(params![after, agent, limit], record)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .map(decode)
                    .collect()
            })
            .await?
    }
}
