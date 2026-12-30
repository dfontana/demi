//! Socket admission happens before spawning the asynchronous RPC, so a
//! request already read under the old epoch cannot run in a later epoch.
use super::*;
use demi_protocol::ids::RequestId;
use demi_protocol::interaction::{InteractionRequest, InteractionResponse, RequestBody};

pub(super) fn require_authority_owner(
    kind: Option<ClientKind>,
    caller: Option<&AgentId>,
) -> std::result::Result<(), RpcError> {
    if is_owner_client(kind, caller) {
        Ok(())
    } else {
        Err(no_effect(
            NoEffect::Refused,
            "project transfers are owner-only",
        ))
    }
}

pub(super) fn validate_operation_id(id: &str) -> std::result::Result<(), RpcError> {
    if id.len() == 26
        && id.as_bytes()[0] <= b'7'
        && id
            .bytes()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
    {
        Ok(())
    } else {
        Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "operation ID must be a canonical uppercase ULID",
        ))
    }
}

pub(super) fn authority_mutation(method: &str) -> bool {
    matches!(
        method,
        rpc_method::PROJECT_TAKE
            | rpc_method::PROJECT_TAKE_QUIET
            | rpc_method::PROJECT_HANDBACK_QUIET
            | rpc_method::PROJECT_HANDBACK_LIVE
            | rpc_method::PROJECT_TAKE_ARCHIVE
            | rpc_method::DIRECTOR_NEW
            | rpc_method::DIRECTOR_FRESH
            | rpc_method::AGENTS_SEND
            | rpc_method::PROJECT_REPLY_HANDOFF
            | rpc_method::PROJECT_DISMISS_HANDOFF
            | rpc_method::ATTACHMENTS_BEGIN
            | rpc_method::ATTACHMENTS_SEND
            | rpc_method::AGENTS_SPAWN
            | rpc_method::REQUESTS_RESPOND
            | rpc_method::AGENTS_CONFIGURE
            | rpc_method::AGENTS_COMPACT
            | rpc_method::AGENTS_CONTROL
            | rpc_method::AGENTS_INTERRUPT
            | rpc_method::AGENTS_DEQUEUE
            | rpc_method::PROJECT_RECOVER_HELD
            | rpc_method::AGENTS_STOP
            | rpc_method::AGENTS_PARK_IDLE
            | rpc_method::AGENTS_UNPARK
            | rpc_method::AGENTS_REMOVE
            | rpc_method::AGENTS_RESUME
            | rpc_method::ATTACH_BEGIN
            | rpc_method::ATTACH_END
            | rpc_method::ATTACH_RELEASE
            | rpc_method::WORKSPACES_FORGET
            | rpc_method::ARTIFACTS_REMOVE
            | rpc_method::ARTIFACTS_UNPUBLISH
    )
}

pub(super) fn admit_rpc(
    d: &Daemon,
    method: &str,
    p: &Value,
    caller: Option<&AgentId>,
    kind: Option<ClientKind>,
) -> std::result::Result<Vec<Permit>, RpcError> {
    let mut permits = Vec::new();
    let grant = |target: &AgentId, action| {
        d.reg
            .coordination
            .admit(&d.reg, caller, target, action)
            .map_err(|reason| no_effect(NoEffect::Refused, reason))
    };
    let legacy_cli = kind == Some(ClientKind::Cli);
    match method {
        rpc_method::PROJECT_RECOVER_HELD => {
            require_authority_owner(kind, caller)?;
            let p: demi_protocol::project::ProjectRecoverHeldParams = params(p.clone())?;
            permits.push(grant(&p.id, Action::Mutate)?);
        }
        rpc_method::PROJECT_REPLY_HANDOFF => {
            require_authority_owner(kind, caller)?;
            let target = params::<project::HandoffReplyParams>(p.clone())?.target;
            let fence = authority::AuthorityFence {
                lead_id: target.authority.lead_id.clone(),
                revision: target.authority.revision,
            };
            permits.push(grant(
                &fence.lead_id,
                Action::Send {
                    fence: Some(&fence),
                    legacy_cli: false,
                },
            )?);
        }
        rpc_method::PROJECT_DISMISS_HANDOFF => {
            require_authority_owner(kind, caller)?;
            let target = params::<project::HandoffTarget>(p.clone())?;
            permits.push(grant(&target.authority.lead_id, Action::Mutate)?);
        }
        rpc_method::AGENTS_SEND => {
            let p: AuthorityParams<SendParams> = params(p.clone())?;
            permits.push(grant(
                &p.target.id,
                Action::Send {
                    fence: p.authority.as_ref(),
                    legacy_cli,
                },
            )?);
        }
        rpc_method::ATTACHMENTS_BEGIN | rpc_method::ATTACHMENTS_SEND => {
            require_attachment_owner(kind, caller)?;
            // Fence the actual actor command across the existing receipt path.
            let (draft, launch, generation) = if method == rpc_method::ATTACHMENTS_BEGIN {
                let p = params::<AttachmentBeginParams>(p.clone())?;
                (p.draft, p.writer_launch, p.conversation_generation)
            } else {
                let p = params::<AttachmentSendParams>(p.clone())?;
                (p.draft, p.writer_launch, p.conversation_generation)
            };
            let (permit, _) = crate::attachments::admit(d, &draft, launch, generation)
                .map_err(|reason| no_effect(NoEffect::Refused, reason))?;
            permits.push(permit);
        }
        rpc_method::REQUESTS_RESPOND => {
            // Let the handler retain its detailed form diagnostics for invalid
            // bodies; do not let malformed fence fields silently disappear.
            let request = p
                .get("requestId")
                .and_then(Value::as_str)
                .map(RequestId::from);
            let Some(request) = request else {
                return Ok(permits);
            };
            let fence = p
                .get("authority")
                .filter(|v| !v.is_null())
                .cloned()
                .map(params)
                .transpose()?;
            if let Some((r, _)) = d.reg.request(&request).map_err(refused)? {
                if !may_see_request(d, caller, &request).map_err(refused)? {
                    return Err(no_effect(
                        NoEffect::Refused,
                        "this request stays with the owner",
                    ));
                }
                permits.push(grant(
                    &r.agent_id,
                    Action::Respond {
                        fence: fence.as_ref(),
                    },
                )?);
            }
        }
        rpc_method::WORKSPACES_FORGET => {
            let p: ForgetWorkspaceParams = params(p.clone())?;
            let (target, ws) = agent_workspace(d, &p.id)?;
            permits.push(grant(&target.id, Action::Mutate)?);
            // A caller may name an orphan/other alias for the same workspace.
            for a in d
                .reg
                .agents()
                .map_err(refused)?
                .into_iter()
                .filter(|a| a.workspace_id.as_ref() == Some(&ws.id) && a.id != target.id)
            {
                permits.push(grant(&a.id, Action::Mutate)?);
            }
        }
        rpc_method::AGENTS_REMOVE => {
            let p: RemoveParams = params(p.clone())?;
            let target = agent(d, &p.id)?;
            let owner = is_owner_client(kind, caller);
            permits.push(grant(&target.id, Action::Remove { owner })?);
            if p.workspace != RemoveWorkspace::Keep
                && let Some(ws) = target.workspace_id
            {
                for a in d
                    .reg
                    .agents()
                    .map_err(refused)?
                    .into_iter()
                    .filter(|a| a.workspace_id.as_ref() == Some(&ws) && a.id != p.id)
                {
                    permits.push(grant(&a.id, Action::Mutate)?);
                }
            }
        }
        rpc_method::AGENTS_SPAWN => {
            let p: SpawnSpec = params(p.clone())?;
            if let Some(parent) = p.parent_id.or_else(|| caller.cloned()) {
                permits.push(grant(&parent, Action::Mutate)?);
            }
            if let Some(demi_protocol::agent::WorkspaceReq::Join { workspace_id }) = p.workspace {
                for a in d
                    .reg
                    .agents()
                    .map_err(refused)?
                    .into_iter()
                    .filter(|a| a.workspace_id.as_ref() == Some(&workspace_id))
                {
                    permits.push(grant(&a.id, Action::Mutate)?);
                }
            }
        }
        rpc_method::ARTIFACTS_REMOVE => {
            let p: demi_protocol::artifact::ArtifactRemoveParams = params(p.clone())?;
            if let Some(creator) = p.creator.or_else(|| caller.cloned()) {
                permits.push(grant(&creator, Action::Mutate)?);
            }
        }
        rpc_method::ARTIFACTS_UNPUBLISH => {
            require_artifact_owner_tui(kind, caller)?;
            let p: demi_protocol::artifact::ArtifactUnpublishParams = params(p.clone())?;
            permits.push(grant(&p.creator, Action::Mutate)?);
        }
        rpc_method::AGENTS_RESOLVE => {
            if caller.is_some() {
                let p: ResolveParams = params(p.clone())?;
                if let Ok(rec) = crate::registry::Registry::resolve_agent_from(
                    &p.agent,
                    visible_agents(d, caller)?,
                ) {
                    permits.push(grant(&rec.id, Action::Read)?);
                }
            }
        }
        rpc_method::AGENTS_LIST | rpc_method::REQUESTS_LIST | rpc_method::DAEMON_STATUS => {
            if caller.is_some() {
                // Exact request scopes are separately checked by the handler;
                // aggregate calls keep unrelated visible projects available.
                for a in visible_agents(d, caller)? {
                    if let Ok(permit) = grant(&a.id, Action::Read) {
                        permits.push(permit);
                    }
                }
            }
        }
        rpc_method::TRANSCRIPT_GET
        | rpc_method::AGENTS_GET
        | rpc_method::AGENTS_RESULT
        | rpc_method::AGENTS_COMMANDS
        | rpc_method::AGENTS_MODELS
        | rpc_method::AGENTS_SCOPED_MODELS
        | rpc_method::ATTACH_STATUS
        | rpc_method::WORKSPACES_DIFF => {
            if let Some(id) = p.get("id").and_then(Value::as_str) {
                permits.push(grant(&AgentId::from(id), Action::Read)?);
            }
        }
        rpc_method::AGENTS_CONFIGURE
        | rpc_method::AGENTS_COMPACT
        | rpc_method::AGENTS_CONTROL
        | rpc_method::AGENTS_INTERRUPT
        | rpc_method::AGENTS_DEQUEUE
        | rpc_method::AGENTS_STOP
        | rpc_method::AGENTS_PARK_IDLE
        | rpc_method::AGENTS_UNPARK
        | rpc_method::AGENTS_RESUME
        | rpc_method::ATTACH_BEGIN
        | rpc_method::ATTACH_END
        | rpc_method::ATTACH_RELEASE => {
            if let Some(id) = p.get("id").and_then(Value::as_str) {
                permits.push(grant(&AgentId::from(id), Action::Mutate)?);
            }
        }
        _ => {}
    }
    Ok(permits)
}

/// The handler may change while a request is still open. Access to that
/// request and its reply follows the original audience, not the new handler.
pub(super) fn may_see_request(
    d: &Daemon,
    caller: Option<&AgentId>,
    request: &RequestId,
) -> crate::util::Result<bool> {
    if let Some(caller) = caller
        && let Some(lead) = d.reg.private_request(request)?
    {
        return d.reg.accepts_private(caller, &lead);
    }
    Ok(true)
}

pub(super) fn visible_requests(
    d: &Daemon,
    caller: Option<&AgentId>,
    id: &AgentId,
) -> std::result::Result<Vec<InteractionRequest>, RpcError> {
    let mut rows = Vec::new();
    for request in d.reg.open_requests(Some(id)).map_err(refused)? {
        if may_see_request(d, caller, &request.id).map_err(refused)? {
            rows.push(request);
        }
    }
    Ok(rows)
}

/// Transcript, copy/export and a raw attach all expose the same conversation.
pub(super) fn require_history_access(
    d: &Daemon,
    caller: Option<&AgentId>,
    id: &AgentId,
) -> std::result::Result<(), RpcError> {
    if let Some(caller) = caller
        && let Some(a) = d.reg.authority(id).map_err(refused)?
        && !d.reg.accepts_private(caller, &a.lead_id).map_err(refused)?
        && d.reg.protected_history(id).map_err(refused)?
    {
        return Err(no_effect(
            NoEffect::Refused,
            "this conversation contains earlier private work",
        ));
    }
    Ok(())
}

pub(super) fn visible_row(
    d: &Daemon,
    caller: Option<&AgentId>,
    rec: &crate::registry::AgentRecord,
) -> crate::util::Result<demi_protocol::agent::AgentRow> {
    let mut row = d.reg.row(rec)?;
    // A workspace can be joined from another tree or branch. Membership
    // doesn't make the cleanup lead visible through the joiner's row.
    if let Some(caller) = caller
        && let Some(lead) = &row.workspace_project_lead
        && row
            .project_authority
            .as_ref()
            .is_none_or(|a| &a.lead_id != lead)
        && visible_agent(d, Some(caller), lead).is_err()
    {
        row.workspace_project_lead = None;
    }
    if let Some(caller) = caller
        && let Some(a) = &row.project_authority
        && !d.reg.accepts_private(caller, &a.lead_id)?
        && d.reg.protected_history(&rec.id)?
    {
        // These fields are arbitrary harness text, not bare status facts.
        row.queued.clear();
        row.widgets.clear();
        row.extension_status.clear();
        row.last_activity = None;
        match &mut row.lifecycle {
            Lifecycle::Interrupted { reason } => *reason = None,
            Lifecycle::Failed { message } => *message = "earlier private work failed".into(),
            _ => {}
        }
        row.open_requests = visible_requests(d, Some(caller), &rec.id)
            .map_err(|_| "cannot determine request visibility".to_string())?
            .len() as u32;
    }
    Ok(row)
}

/// A canonical offered choice is safe to preview, but free-form fields, URL
/// flows, credentials and extension metadata must not become return mail.
fn confirmed_choice(
    request: &demi_protocol::acp::CreateElicitationRequest,
    answer: &demi_protocol::acp::ElicitationAcceptAction,
) -> Option<String> {
    use demi_protocol::acp::{
        ElicitationContentValue as Value, ElicitationMode, ElicitationPropertySchema as Schema,
    };
    let ElicitationMode::Form(form) = &request.mode else {
        return None;
    };
    let fields = answer.content.as_ref()?;
    if fields.len() != 1 || form.requested_schema.properties.len() != 1 {
        return None;
    }
    let (field, value) = fields.first_key_value()?;
    match (form.requested_schema.properties.get(field)?, value) {
        (Schema::Boolean(_), Value::Boolean(b)) => Some(if *b { "Yes" } else { "No" }.into()),
        (Schema::String(schema), Value::String(selected)) => {
            let meta = demi_protocol::meta::DemiMeta::read(request.meta.as_ref());
            if meta.custom_answer_option.as_deref() == Some(selected.as_str()) {
                return None;
            }
            if schema.enum_values.as_ref().is_some_and(|choices| {
                choices.iter().filter(|choice| *choice == selected).count() == 1
            }) {
                return Some(selected.clone());
            }
            let mut choices = schema
                .one_of
                .as_ref()?
                .iter()
                .filter(|choice| choice.value == *selected);
            let choice = choices.next()?;
            choices.next().is_none().then(|| choice.title.clone())
        }
        _ => None,
    }
}

/// The receipt authorizes reporting only the canonical response, never the
/// request body, transcript, or extension metadata. Use a human-readable
/// label when the selected permission has an exact option.
pub(super) fn confirmed_outcome(
    req: &InteractionRequest,
    response: &InteractionResponse,
) -> Option<ConfirmedOutcome> {
    use demi_protocol::acp::{ElicitationAction, RequestPermissionOutcome};
    let text = match (&req.body, response) {
        (RequestBody::Permission(request), InteractionResponse::Permission(response)) => {
            match &response.outcome {
                RequestPermissionOutcome::Cancelled => "Cancelled".into(),
                RequestPermissionOutcome::Selected(selected) => request
                    .options
                    .iter()
                    .find(|o| o.option_id == selected.option_id)?
                    .name
                    .clone(),
                _ => return None,
            }
        }
        (RequestBody::Elicitation(request), InteractionResponse::Elicitation(response)) => {
            match &response.action {
                ElicitationAction::Decline => "Declined".into(),
                ElicitationAction::Cancel => "Cancelled".into(),
                ElicitationAction::Accept(accept) => confirmed_choice(request, accept)
                    .unwrap_or_else(|| {
                        "Accepted; form contents stay in the original request".into()
                    }),
                _ => return None,
            }
        }
        _ => return None,
    };
    const MAX: usize = 509;
    let text: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let mut text = if text.len() > MAX {
        format!("{}…", &text[..text.floor_char_boundary(MAX)])
    } else {
        text
    };
    if text.trim().is_empty() {
        text = "Accepted (blank)".into();
    }
    Some(ConfirmedOutcome {
        request_id: req.id.clone(),
        agent_id: req.agent_id.clone(),
        text,
    })
}
