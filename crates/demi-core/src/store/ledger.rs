//! Trusted native invocation protocol. Recognized model controls require a host-minted
//! RunAuthority; the legacy ledger API remains a trusted owner alias.
use super::*;
use crate::model::{
    EffectClass, Invocation, InvocationIntent, InvocationState, NativeCallOutcome, Resolution,
};

fn native_outcome(db: &rusqlite::Connection, id: &str) -> Result<Option<NativeCallOutcome>> {
    let row: Option<(String, Option<String>, Option<String>)> = db
        .query_row(
            "SELECT call_id,result,recovery_evidence FROM native_calls WHERE invocation_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let published = db.query_row("SELECT EXISTS(SELECT 1 FROM native_calls n JOIN messages m ON m.agent_id=n.agent_id WHERE n.invocation_id=?1 AND m.role='tool_result' AND json_extract(m.content,'$.call_id')=n.call_id)",[id],|r|r.get::<_,bool>(0))?;
    Ok(row.map(|(call_id, result, recovery_evidence)| {
        let error = result
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|value| value.get("error")?.as_str().map(str::to_owned))
            .filter(|code| {
                matches!(
                    code.as_str(),
                    "denied"
                        | "invalid_arguments"
                        | "cancelled"
                        | "limit"
                        | "unavailable"
                        | "permission"
                        | "io"
                        | "tool_round_limit"
                        | "interrupted"
                )
            });
        NativeCallOutcome {
            call_id,
            published,
            status: if result.is_none() {
                "pending"
            } else if error.is_some() {
                "error"
            } else {
                "output"
            }
            .into(),
            error,
            recovery_evidence,
        }
    }))
}
use crate::provider::{ProviderFailure, ProviderResponse, ProviderSelection, ProviderTurn};

fn provider_turn(db: &rusqlite::Connection, id: &str) -> Result<Option<ProviderTurn>> {
    let row: Option<(String, String, Option<String>, Option<String>)> = db
        .query_row(
            "SELECT provider,model,response,error FROM provider_turns WHERE invocation_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    row.map(|(provider, model, response, error)| {
        Ok(ProviderTurn {
            selection: ProviderSelection { provider, model },
            response: response.map(|v| serde_json::from_str(&v)).transpose()?,
            error: error.map(|v| serde_json::from_str(&v)).transpose()?,
        })
    })
    .transpose()
}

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
        provider_turn: None,
        native_call: None,
    })
}
pub(super) fn lookup(tx: &rusqlite::Connection, id: &str) -> Result<Option<Invocation>> {
    let mut entry = tx
        .query_row(
            "SELECT seq,intent,state,evidence FROM invocations WHERE id=?1",
            [id],
            record,
        )
        .optional()?
        .map(decode)
        .transpose()?;
    if let Some(entry) = &mut entry {
        entry.provider_turn = provider_turn(tx, id)?;
        entry.native_call = native_outcome(tx, id)?;
    }
    Ok(entry)
}
fn approval_bound(tx: &Transaction<'_>, id: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM approvals WHERE id=?1)",
        [id],
        |r| r.get(0),
    )?)
}
fn current(tx: &Transaction<'_>, intent: &InvocationIntent) -> Result<bool> {
    active(tx, &intent.agent_id, &intent.run_id, intent.generation)
}

// Preserve the first observation, but make knowledge of success monotonic: an
// earlier error must not hide later success from reconciliation. At most one
// success marker is prepended, so repeated notifications cannot grow evidence.
pub(super) fn late_observation(
    tx: &Transaction<'_>,
    entry: &Invocation,
    evidence: &str,
) -> Result<()> {
    let evidence = match entry.evidence.as_deref() {
        Some(previous)
            if evidence.starts_with("late successful")
                && !previous.starts_with("late successful") =>
        {
            format!("{evidence}; earlier observation: {previous}")
        }
        Some(previous) => previous.to_owned(),
        None => evidence.to_owned(),
    };
    tx.execute(
        "UPDATE invocations SET state='unknown', evidence=?2 WHERE id=?1 AND state IN ('started','unknown')",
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
        self.prepare_provider_invocation(intent, None).await
    }

    /// Atomically record the *actual* selection with intent, before dispatch/network.
    pub async fn prepare_provider_invocation(
        &self,
        intent: InvocationIntent,
        selection: Option<ProviderSelection>,
    ) -> Result<Invocation> {
        validate_intent(&intent)?;
        if let Some(s) = &selection {
            ensure!(
                !s.provider.is_empty()
                    && s.provider.len() <= 64
                    && s.provider
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && !s.model.is_empty()
                    && s.model.len() <= 128
                    && s.model
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-:/".contains(&b)),
                "invalid provider selection"
            );
        }
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            ensure!(current(&tx, &intent)?, "stale invocation cannot prepare");
            ensure!(!approval_calls::pending_for_run(&tx, &intent.run_id)?, "parked call must be paired before another invocation");
            if let Some(existing) = lookup(&tx, &intent.id)? {
                ensure!(existing.intent == intent && existing.provider_turn.as_ref().map(|t| &t.selection) == selection.as_ref(), "invocation id reused with different content");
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
            if let Some(s) = &selection {
                tx.execute("INSERT INTO provider_turns(invocation_id,provider,model) VALUES (?1,?2,?3)",
                    params![intent.id,s.provider,s.model])?;
            }
            event(&tx, &intent.agent_id, "invocation_intent", json!({"id":intent.id,"class":intent.class,"run_id":intent.run_id}))?;
            tx.commit()?;
            Ok(Invocation { sequence, intent, state: InvocationState::Intent, evidence: None,
                provider_turn: selection.map(|selection| ProviderTurn {selection,response:None,error:None}), native_call: None })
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
                    !approval_bound(&tx, &id)?,
                    "approval-bound invocation requires approved dispatch"
                );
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
        self.finish_provider_invocation(id, text, waiting_input, None)
            .await
    }

    /// Host-owned model control calls require the opaque handle minted at claim.
    /// Reject wrong-Store/stale/forged Work even if an invocation ID is known.
    pub async fn finish_authorized_provider_invocation(
        &self,
        authority: &RunAuthority,
        id: &str,
        text: &str,
        waiting_input: bool,
        response: Option<ProviderResponse>,
    ) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &authority.identity),
            "wrong_store_authority"
        );
        self.finish_provider_inner(
            id,
            text,
            waiting_input,
            response,
            Some((
                authority.run_id.clone(),
                authority.agent_id.clone(),
                authority.generation,
            )),
            false,
            None,
            None,
        )
        .await
    }

    /// Runtime-only opt-in dispatch: provider proposals remain data until a host is installed.
    pub async fn finish_authorized_native_provider_invocation(
        &self,
        authority: &RunAuthority,
        id: &str,
        text: &str,
        waiting_input: bool,
        response: Option<ProviderResponse>,
    ) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &authority.identity),
            "wrong_store_authority"
        );
        self.finish_provider_inner(
            id,
            text,
            waiting_input,
            response,
            Some((
                authority.run_id.clone(),
                authority.agent_id.clone(),
                authority.generation,
            )),
            true,
            None,
            None,
        )
        .await
    }

    pub(super) async fn finish_native_task_provider_inner(
        &self,
        run: crate::native_policy::NativeRun,
        id: &str,
        response: ProviderResponse,
    ) -> Result<bool> {
        ensure!(
            crate::native_policy::valid_proposal(&response),
            "invalid native proposal"
        );
        let text = response.text.clone();
        self.finish_provider_inner(
            id,
            &text,
            false,
            Some(response),
            None,
            false,
            Some(run),
            None,
        )
        .await
    }

    /// Trusted native compatibility API. It cannot dispatch model control proposals.
    pub async fn finish_provider_invocation(
        &self,
        id: &str,
        text: &str,
        waiting_input: bool,
        response: Option<ProviderResponse>,
    ) -> Result<bool> {
        self.finish_provider_inner(id, text, waiting_input, response, None, false, None, None)
            .await
    }

    pub(crate) async fn finish_task_control_provider(
        &self,
        authority: &RunAuthority,
        id: &str,
        response: ProviderResponse,
        dispatch: crate::tasks::TaskDispatch,
    ) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &authority.identity)
                && Arc::ptr_eq(&self.identity, &dispatch.run.policy.identity)
                && authority.run_id == dispatch.run.context.run_id
                && authority.agent_id == dispatch.run.context.agent_id
                && authority.generation == dispatch.run.context.generation,
            "wrong_store_authority"
        );
        let text = response.text.clone();
        self.finish_provider_inner(
            id,
            &text,
            false,
            Some(response),
            Some((
                authority.run_id.clone(),
                authority.agent_id.clone(),
                authority.generation,
            )),
            false,
            None,
            Some(dispatch),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)] // Closed legacy and ordinary-native routes share atomic provider finalization.
    async fn finish_provider_inner(
        &self,
        id: &str,
        text: &str,
        waiting_input: bool,
        response: Option<ProviderResponse>,
        authority: Option<(String, String, i64)>,
        native_enabled: bool,
        native_run: Option<crate::native_policy::NativeRun>,
        task_dispatch: Option<crate::tasks::TaskDispatch>,
    ) -> Result<bool> {
        bounded(id, 128, "invocation id")?;
        bounded(text, 65536, "reply")?;
        if let Some(r) = &response {
            ensure!(
                r.text == text
                    && serde_json::to_vec(r)?.len() <= 65536
                    && r.tool_calls.len() <= 16
                    && r.tool_calls.iter().all(|c| !c.id.is_empty()),
                "invalid provider response size or identity"
            );
            if native_enabled
                && r.tool_calls.len() == 1
                && crate::native::is_read(&r.tool_calls[0].name)
            {
                ensure!(
                    crate::native::valid_proposal(r),
                    "invalid native provider proposal"
                );
            }
        }
        let (id, text) = (id.to_owned(), text.to_owned());
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let entry = lookup(&tx, &id)?.context("unknown invocation")?;
            ensure!(!approval_bound(&tx, &id)?, "approval-bound invocation requires approved completion");
            if matches!(entry.state, InvocationState::Succeeded | InvocationState::Failed | InvocationState::NotStarted | InvocationState::Cancelled) {
                return Ok(false); // Never revise an operator's resolution with a late response.
            }
            ensure!(entry.state == InvocationState::Started || entry.state == InvocationState::Unknown,
                "invocation was not dispatched");
            let task_current = match &task_dispatch {
                Some(dispatch) => native_policy::live(&tx, &dispatch.run.context)?,
                None => true,
            };
            if !current(&tx, &entry.intent)? || !task_current {
                late_observation(&tx, &entry, "late successful response observed after fence; external outcome may have occurred")?;
                tx.commit()?;
                return Ok(false);
            }
            ensure!(entry.state == InvocationState::Started, "unknown invocation cannot complete a run");
            let outstanding: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM invocations WHERE run_id=?1 AND id<>?2 AND state IN ('intent','started'))", params![entry.intent.run_id, id], |r| r.get(0))?;
            ensure!(!outstanding, "another invocation is still outstanding for this run");
            if let Some(response) = &response {
                ensure!(entry.provider_turn.is_some(), "missing provider selection");
                tx.execute("UPDATE provider_turns SET response=?2 WHERE invocation_id=?1",
                    params![id, serde_json::to_string(response)?])?;
            }
            tx.execute("UPDATE invocations SET state='succeeded' WHERE id=?1", [&id])?;
            if let Some(r) = response.as_ref().filter(|r| r.tool_calls.len() == 1 && delegation::is_control(&r.tool_calls[0].name)) {
                ensure!(authority.as_ref().is_some_and(|(run,agent,generation)| run == &entry.intent.run_id && agent == &entry.intent.agent_id && *generation == entry.intent.generation), "run_authority_required");
                ensure!(!waiting_input, "control call cannot also request legacy input");
                let actor = get_agent(&tx, &entry.intent.agent_id)?;
                delegation::commit_calls(&tx, &actor, &entry.intent.run_id, r, task_dispatch.as_ref())?;
            } else if let Some(r) = response.as_ref().filter(|r| native_enabled && r.tool_calls.len() == 1 && crate::native::is_read(&r.tool_calls[0].name)) {
                ensure!(authority.as_ref().is_some_and(|(run,agent,generation)| run == &entry.intent.run_id && agent == &entry.intent.agent_id && *generation == entry.intent.generation), "run_authority_required");
                ensure!(!waiting_input, "native call cannot request legacy input");
                native::commit(&tx, &entry.intent, r)?;
            } else if let (Some(run), Some(response)) = (&native_run, &response) {
                ensure!(!waiting_input && entry.intent.class == EffectClass::ProviderBillable, "native provider invocation required");
                native_policy::commit(&tx, &entry.intent, response, run)?;
            } else {
                finish_tx(&tx, &entry.intent.agent_id, &entry.intent.run_id, &text, waiting_input,
                    response.as_ref().is_some_and(|r| !r.tool_calls.is_empty()))?;
            }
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
                ensure!(
                    !approval_bound(&tx, &id)?,
                    "approval-bound invocation requires approved completion"
                );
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
        self.fail_provider_invocation(id, reason, None).await
    }

    /// Error fields are allowlisted; never persist raw provider errors or HTTP bodies.
    pub async fn fail_provider_invocation(
        &self,
        id: &str,
        reason: &str,
        failure: Option<ProviderFailure>,
    ) -> Result<bool> {
        bounded(id, 128, "invocation id")?;
        bounded(reason, 65536, "reason")?;
        let (id, reason) = (id.to_owned(), reason.to_owned());
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let entry = lookup(&tx, &id)?.context("unknown invocation")?;
            ensure!(!approval_calls::bound(&tx, &id)?, "parked approval requires receipt-bound failure");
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
            if let Some(failure) = &failure {
                ensure!(entry.provider_turn.is_some(), "missing provider selection");
                tx.execute("UPDATE provider_turns SET error=?2 WHERE invocation_id=?1",
                    params![id, serde_json::to_string(failure)?])?;
            }
            settle_run_invocations(&tx, &entry.intent.agent_id, false)?;
            tx.execute("UPDATE agents SET state='needs_attention', active_run=NULL, generation=generation+1 WHERE id=?1", [&entry.intent.agent_id])?;
            tx.execute("UPDATE runs SET state='interrupted' WHERE id=?1", [&entry.intent.run_id])?;
            event(&tx, &entry.intent.agent_id, "invocation_error", json!({"id":id,"reason":reason,"outcome":"unknown"}))?;
            delegation::terminal_task(&tx, &entry.intent.agent_id, Some(&entry.intent.run_id), "", "error")?;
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
                    .map(|row| {
                        let mut entry = decode(row)?;
                        entry.provider_turn = provider_turn(db, &entry.intent.id)?;
                        entry.native_call = native_outcome(db, &entry.intent.id)?;
                        Ok(entry)
                    })
                    .collect()
            })
            .await?
    }
}
