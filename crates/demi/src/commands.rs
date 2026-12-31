//! Human-facing CLI handlers. Typed wire operations live in client::api.

use std::collections::{BTreeSet, HashMap, HashSet};

use demi_daemon::util::Result;

use demi_protocol::acp::{
    ContentBlock, CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction,
    ElicitationContentValue, ElicitationMode, ElicitationPropertySchema, SessionUpdate,
    StringPropertySchema, ToolCallStatus,
};
use demi_protocol::agent::{
    AgentRow, Lifecycle, McpSel, Role, SpawnSpec, StopReason, WorkspaceReq,
};
use demi_protocol::authority::{
    AUTHORITY_CAPABILITY, AuthorityFence, LIVE_HANDOFF_CAPABILITY, ProjectHandler,
};
use demi_protocol::cache::{CacheEntry, CacheListResult, CachePruneParams};
use demi_protocol::control::ModelInfo;
use demi_protocol::daemon::{
    DirectorCreateParams, Disposition, RequestsListParams, SendMode, StopMode,
    WRITER_REVIEW_CAPABILITY,
};
use demi_protocol::history::RemoveWorkspace;
use demi_protocol::ids::{AgentId, WorkspaceId};
use demi_protocol::interaction::{InteractionResponse, RequestBody};

use crate::client::CallError;

use super::{
    AgentAction, CacheAction, Client, Cmd, DataAction, DirectorAction, Dispatch, InboxAction,
    MessageAction, RepairAction,
};

const NAME_MIN_WIDTH: usize = 10;
const STATE_MIN_WIDTH: usize = 13;
const DIFF_MIN_WIDTH: usize = 11;
const STATUS_WIDTH: usize = 13;
const CONTEXT_WIDTH: usize = 5;
const COST_WIDTH: usize = 8;
const REQUESTS_WIDTH: usize = 3;

pub(super) fn command(c: &mut Client, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Agent(action) => agents(c, action),
        Cmd::Message(MessageAction::Send {
            agent,
            follow_up,
            steer,
            text,
        }) => send(c, agent, follow_up, steer, text),
        Cmd::Message(MessageAction::Interrupt { agents }) => {
            each_agent(c, agents, "interrupted", interrupt)
        }
        Cmd::Message(MessageAction::Inbox(InboxAction::Ls)) => inbox(c),
        Cmd::Message(MessageAction::Inbox(InboxAction::Reply {
            request,
            value,
            cancel,
        })) => answer(c, request, value, cancel),
        Cmd::Data(DataAction::Models {
            agent,
            model: value,
        }) => model(c, agent, value),
        Cmd::Data(DataAction::Transcript { agent }) => show(c, agent),
        Cmd::Data(DataAction::Board(read)) => super::board::read(c, read),
        Cmd::Repair(RepairAction::Cache(CacheAction::Ls { json })) => cache_list(c, json),
        Cmd::Repair(RepairAction::Cache(CacheAction::Prune {
            scope_id,
            apply,
            json,
        })) => cache_prune(c, scope_id, apply, json),
        Cmd::Daemon { .. }
        | Cmd::Data(DataAction::Artifacts(_))
        | Cmd::Repair(RepairAction::Doctor | RepairAction::Attach { .. }) => {
            unreachable!("handled before connecting")
        }
    }
}

fn agents(c: &mut Client, action: AgentAction) -> Result<()> {
    match action {
        AgentAction::Director(DirectorAction::Recreate) => director_new(c),
        AgentAction::Director(DirectorAction::Add { name, task }) => {
            let result = c.director_create(DirectorCreateParams {
                name,
                task,
                repo_keys: Vec::new(),
            })?;
            outln!("{}  {} (independent director)", result.name, result.id);
            Ok(())
        }
        AgentAction::Dispatch(d) => dispatch(c, d),
        AgentAction::Ls { json } => list(c, json),
        AgentAction::Stop { agents, kill } => {
            each_agent(c, agents, "stopped", |c, a| stop(c, a, kill))
        }
        AgentAction::Resume {
            agents,
            all,
            confirm_writer_stopped,
        } => resume(c, agents, all, confirm_writer_stopped),
        AgentAction::Remove {
            agents,
            keep_workspace,
        } => remove(c, agents, keep_workspace),
    }
}

fn director_new(c: &mut Client) -> Result<()> {
    let result = c.director_new()?;
    outln!("{}  {} (fresh director session)", result.name, result.id);
    Ok(())
}

fn cache_list(c: &mut Client, json: bool) -> Result<()> {
    let inventory = c.cache_list()?;
    if json {
        print_json(&inventory)?;
        return Ok(());
    }
    print_cache_list(&inventory);
    Ok(())
}

fn print_cache_list(inventory: &CacheListResult) {
    if inventory.entries.is_empty() {
        outln!("(no managed cache scopes)");
    } else {
        let scope_width = inventory
            .entries
            .iter()
            .map(|entry| entry.scope_id.len())
            .fold("SCOPE_ID".len(), usize::max);
        outln!(
            "{:<scope_width$}  {:<9} {:>10}  {:<8} PATH",
            "SCOPE_ID",
            "KIND",
            "SIZE",
            "STATE"
        );
        for entry in &inventory.entries {
            let state = if entry.pending {
                "pending"
            } else if entry.blockers.is_empty() {
                "ready"
            } else {
                "blocked"
            };
            outln!(
                "{:<scope_width$}  {:<9} {:>10}  {:<8} {}",
                entry.scope_id,
                cache_kind(entry),
                cache_size(entry.allocated_bytes),
                state,
                entry.path.display()
            );
            outln!("  checkout: {}", entry.source_root.display());
            print_cache_conditions(entry);
        }
    }
}

fn cache_prune(c: &mut Client, scope_id: String, apply: bool, json: bool) -> Result<()> {
    let result = c.cache_prune(CachePruneParams { scope_id, apply })?;
    if json {
        print_json(&result)?;
        return Ok(());
    }
    if result.removed {
        outln!(
            "pruned {} ({}) at {}",
            result.entry.scope_id,
            cache_size(result.entry.allocated_bytes),
            result.entry.path.display()
        );
    } else if apply {
        outln!(
            "not pruned {} ({}) at {}",
            result.entry.scope_id,
            cache_size(result.entry.allocated_bytes),
            result.entry.path.display()
        );
        print_cache_conditions(&result.entry);
    } else if !result.entry.blockers.is_empty() {
        outln!(
            "preview: {} cannot be pruned yet at {}",
            result.entry.scope_id,
            result.entry.path.display()
        );
        print_cache_conditions(&result.entry);
    } else {
        let action = if result.entry.pending {
            "retry prune of"
        } else {
            "prune"
        };
        outln!(
            "preview: would {action} {} ({}) at {}",
            result.entry.scope_id,
            cache_size(result.entry.allocated_bytes),
            result.entry.path.display()
        );
        outln!(
            "Run `demi repair cache prune {} --apply` to remove it.",
            result.entry.scope_id
        );
    }
    outln!("  recorded source: {}", result.entry.source_root.display());
    Ok(())
}

fn print_cache_conditions(entry: &CacheEntry) {
    if entry.pending {
        if entry.blockers.is_empty() {
            outln!("  cache deletion pending; retry with --apply to finish it");
        } else {
            outln!("  cache deletion pending; resolve blockers before retrying");
        }
    }
    for blocker in &entry.blockers {
        outln!("  blocked: {blocker}");
    }
}

fn cache_kind(entry: &CacheEntry) -> &'static str {
    match entry.kind {
        demi_protocol::cache::CacheKind::Workspace => "workspace",
        demi_protocol::cache::CacheKind::Checkout => "checkout",
    }
}

fn cache_size(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "unknown".into();
    };
    let mut value = bytes as f64;
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

pub(super) fn print_json(value: &impl serde::Serialize) -> Result<()> {
    outln!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|error| error.to_string())?
    );
    Ok(())
}

fn dispatch(c: &mut Client, d: Dispatch) -> Result<()> {
    let cwd = match d.cwd {
        Some(p) => std::fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?,
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let spec = SpawnSpec {
        task: Some(d.task.join(" ")),
        name: d.name,
        role: Role::Worker,
        parent_id: None,
        origin: None,
        harness: None,
        model: d.model,
        thinking: d.thinking,
        tools: d.tools,
        cwd,
        workspace: if d.isolated || d.base.is_some() {
            Some(WorkspaceReq::Isolated { base: d.base })
        } else if let Some(id) = d.join {
            Some(WorkspaceReq::Join {
                workspace_id: demi_protocol::ids::WorkspaceId(id),
            })
        } else {
            d.shared.then_some(WorkspaceReq::Shared)
        },
        mcp: d.mcp.as_deref().map(parse_mcp_selection),
        env: Default::default(),
        limits: None,
        no_queue: d.no_queue,
    };
    let r = c.spawn(spec)?;
    outln!("{}  {}", r.name, r.id);
    eprintln!(
        "Dispatch accepted for {} ({}); startup is not confirmed. Check `demi agent ls` for status.",
        r.name, r.id
    );
    Ok(())
}

fn list(c: &mut Client, json: bool) -> Result<()> {
    let rows = c.agents()?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&rows).unwrap());
        return Ok(());
    }
    // Size NAME and STATE to content (e.g. auto-parked-<N>m, retired names).
    let name_w = rows
        .iter()
        .map(|r| r.name.len())
        .fold(NAME_MIN_WIDTH, usize::max);
    let state_w = rows
        .iter()
        .map(|r| lifecycle(&r.lifecycle).len())
        .fold(STATE_MIN_WIDTH, usize::max);
    let diff_w = rows
        .iter()
        .map(|r| diff_cell(r).len())
        .fold(DIFF_MIN_WIDTH, usize::max);
    outln!(
        "{:<name_w$} {:<state_w$} {:<STATUS_WIDTH$} {:>CONTEXT_WIDTH$} {:>COST_WIDTH$} {:>REQUESTS_WIDTH$} {:>diff_w$}  CWD",
        "NAME",
        "STATE",
        "STATUS",
        "CTX",
        "COST",
        "?",
        "DIFF"
    );
    let mut reasons = Vec::new();
    let mut notices = Vec::new();
    for r in rows {
        if r.held > 0 {
            let n = r.held;
            notices.push((
                r.name.clone(),
                format!(
                    "{n} held message{} wait{} for its next send or resume",
                    if n == 1 { "" } else { "s" },
                    if n == 1 { "s" } else { "" }
                ),
            ));
        }
        match &r.lifecycle {
            Lifecycle::Interrupted {
                reason: Some(reason),
            }
            | Lifecycle::Failed { message: reason } => {
                reasons.push((r.name.clone(), lifecycle(&r.lifecycle), reason.clone()));
            }
            _ => {}
        }
        let status = status_label(&r);
        let ctx = r
            .usage
            .as_ref()
            .and_then(|u| u.context.as_ref()?.percent)
            .map_or("-".into(), |p| format!("{p:.0}%"));
        let cost = r
            .usage
            .as_ref()
            .and_then(|u| u.cost_usd)
            .map_or("-".into(), |c| format!("${c:.2}"));
        let req = if r.open_requests > 0 {
            r.open_requests.to_string()
        } else {
            "-".into()
        };
        let diff = diff_cell(&r);
        let jj = r
            .jj_workspace
            .as_ref()
            .map_or(String::new(), |n| format!("  ({n}@)"));
        outln!(
            "{:<name_w$} {:<state_w$} {:<STATUS_WIDTH$} {:>CONTEXT_WIDTH$} {:>COST_WIDTH$} {:>REQUESTS_WIDTH$} {:>diff_w$}  {}{jj}",
            r.name,
            lifecycle(&r.lifecycle),
            status,
            ctx,
            cost,
            req,
            diff,
            r.cwd.display()
        );
    }
    for (name, notice) in notices {
        outln!("\n{name}: {notice}");
    }
    for (name, state, reason) in reasons {
        let mut lines = reason.lines();
        outln!("\n{name} {state}: {}", lines.next().unwrap_or(""));
        for line in lines {
            outln!("  | {line}");
        }
    }
    Ok(())
}

fn send(
    c: &mut Client,
    agent: String,
    follow_up: bool,
    steer: bool,
    text: Vec<String>,
) -> Result<()> {
    let a = resolve(c, &agent)?;
    let mode = if follow_up {
        SendMode::FollowUp
    } else if steer {
        SendMode::Steer
    } else {
        SendMode::Auto
    };
    let live_handoff = c.has_capability(LIVE_HANDOFF_CAPABILITY);
    let authority = cli_send_authority(c.has_capability(AUTHORITY_CAPABILITY), live_handoff, &a)?;
    let live_fenced = live_handoff && authority.is_some();
    let result = c
        .send_cli(a.id.clone(), text.join(" "), mode, authority)
        .map_err(|error| cli_send_error(&a.name, live_fenced, error))?;
    let label = match result {
        Disposition::Sent => "sent",
        Disposition::Relaunched => "relaunched",
        Disposition::Queued => "queued",
    };
    outln!("{}: {label}", a.name);
    Ok(())
}

fn cli_send_error(name: &str, live_fenced: bool, error: CallError) -> String {
    if live_fenced && error.no_effect().is_none() {
        // Loss of the reply does not prove the daemon didn't accept the draft.
        format!("{name}: send not confirmed; check the conversation before retrying: {error}")
    } else {
        error.into()
    }
}

fn cli_send_authority(
    authority_capability: bool,
    live_handoff: bool,
    agent: &AgentRow,
) -> Result<Option<AuthorityFence>> {
    let Some(authority) = &agent.project_authority else {
        // No verified authority evidence: preserve the legacy CLI request;
        // the daemon still enforces current project authority.
        return Ok(None);
    };
    if authority_capability && (authority.handler == ProjectHandler::Owner || live_handoff) {
        return Ok(Some(AuthorityFence {
            lead_id: authority.lead_id.clone(),
            revision: authority.revision,
        }));
    }
    if live_handoff || authority.handler == ProjectHandler::Owner {
        return Err(format!(
            "{}: the daemon does not advertise project authority fencing; refresh before sending directly",
            agent.name
        ));
    }
    if authority.revision > 0 {
        return Err(format!(
            "{}: the director currently handles this project; with an up-to-date daemon, open its chat and use Space p h to take over before sending directly",
            agent.name
        ));
    }
    Ok(None)
}

fn cli_response_fence(authority_capability: bool, agent: &AgentRow) -> Option<AuthorityFence> {
    if !authority_capability {
        return None;
    }
    agent
        .project_authority
        .as_ref()
        .map(|authority| AuthorityFence {
            lead_id: authority.lead_id.clone(),
            revision: authority.revision,
        })
}

fn model(c: &mut Client, agent: String, model: Option<String>) -> Result<()> {
    let a = resolve(c, &agent)?;
    let Some(model) = model else {
        let result = c.models(&a.id)?;
        if let Some(current) = result.current_model {
            outln!("{}: current model {current}", a.name);
        }
        for model in result.models {
            outln!("  {}", model_label(&model));
        }
        return Ok(());
    };
    let result = c.configure(a.id, Some(model), None, None)?;
    configured(
        &a.name,
        ("model", result.model),
        ("thinking", result.thinking),
    );
    Ok(())
}

/// The setting just changed, then the other one if known.
fn configured(
    name: &str,
    (label, value): (&str, Option<String>),
    (other_label, other): (&str, Option<String>),
) {
    let other = other.map_or(String::new(), |v| format!(" · {other_label} {v}"));
    outln!(
        "{name}: {label} {}{other}",
        value.as_deref().unwrap_or("unchanged")
    );
}

fn interrupt(c: &mut Client, a: &AgentRow) -> Result<()> {
    let receipt = c.interrupt(&a.id, None)?;
    if let Some(reason) = receipt.native_queue_warning {
        eprintln!("{}: warning: {reason}", a.name);
    }
    if let Some(reason) = receipt.held_queue_warning {
        eprintln!("{}: compaction input still held: {reason}", a.name);
    }
    for text in receipt.cleared {
        outln!("{}: cleared from the queue: {text}", a.name);
    }
    outln!("{}: interrupt requested", a.name);
    Ok(())
}

fn stop(c: &mut Client, a: &AgentRow, kill: bool) -> Result<()> {
    let mode = if kill { StopMode::Kill } else { StopMode::Park };
    c.stop(a.id.clone(), mode, None)?;
    let now = c.agent(&a.id)?.row;
    outln!("{}: {}", a.name, lifecycle(&now.lifecycle));
    Ok(())
}

fn resume(
    c: &mut Client,
    agents: Vec<String>,
    all: bool,
    confirm_writer_stopped: bool,
) -> Result<()> {
    if confirm_writer_stopped {
        validate_writer_confirmation(
            all,
            agents.len(),
            c.has_capability(WRITER_REVIEW_CAPABILITY),
        )?;
    }
    if !all {
        return each_agent(c, agents, "resumed", |c, a| {
            resume_one(c, a, true, confirm_writer_stopped)
        });
    }
    let rows = c.agents()?;
    let targets = demi_tui::resume_all_order(&rows)
        .into_iter()
        .map(|id| {
            let row = rows
                .iter()
                .find(|r| r.id == id)
                .expect("resume ordering selects existing rows")
                .clone();
            (row.name.clone(), Ok(row))
        })
        .collect::<Vec<_>>();
    if targets.is_empty() {
        outln!("no interrupted or rate-limited agents");
    }
    each_target(c, targets, "resumed", |c, a| resume_one(c, a, false, false))
}

fn validate_writer_confirmation(
    all: bool,
    named_agents: usize,
    has_capability: bool,
) -> Result<()> {
    if all || named_agents != 1 {
        return Err("--confirm-writer-stopped requires exactly one named agent and cannot be used with --all".into());
    }
    if !has_capability {
        return Err(format!(
            "daemon does not advertise {WRITER_REVIEW_CAPABILITY}; refusing writer-stopped confirmation"
        ));
    }
    Ok(())
}

fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

fn resume_one(
    c: &mut Client,
    a: &AgentRow,
    repair: bool,
    confirm_writer_stopped: bool,
) -> Result<()> {
    let first = c.resume(&a.id, repair, None)?;
    let result = match first.writer_review.clone() {
        Some(review) if confirm_writer_stopped => c.resume(&a.id, repair, Some(review))?,
        Some(review) => {
            return Err(format!(
                "{}: prior-boot writer launch {} needs owner confirmation. Verify it has stopped; a concurrent writer can damage the session. Then run `demi agent resume --confirm-writer-stopped -- {}`",
                a.name,
                review.launch,
                shell_quote(&a.name)
            ));
        }
        None => first,
    };
    if result.writer_review.is_some() {
        return Err(format!(
            "{}: writer review remained pending after confirmation; agent was not resumed",
            a.name
        ));
    }
    let now = c.agent(&a.id)?.row;
    let status = resume_status(
        result.recovered_after_reboot,
        now.lifecycle == Lifecycle::Queued,
    );
    outln!("{}: {status}", a.name);
    Ok(())
}

fn resume_status(recovered_after_reboot: bool, queued: bool) -> &'static str {
    match (recovered_after_reboot, queued) {
        (true, true) => "queued after reboot (previous writer verified stopped)",
        (true, false) => "resumed after reboot (previous writer verified stopped)",
        (false, true) => "queued",
        (false, false) => "resumed",
    }
}

fn creator_workspace(a: &AgentRow) -> Option<&WorkspaceId> {
    a.workspace_id.as_ref().filter(|ws| {
        a.workspace_creator.as_ref() == Some(&a.id)
            // A legacy isolated row has no creator field. Its derived ID
            // identifies a candidate only; the daemon must prove ownership.
            || a.workspace_creator.is_none() && ws.0 == a.id.0.to_ascii_lowercase()
    })
}

fn remove(c: &mut Client, agents: Vec<String>, keep_workspace: bool) -> Result<()> {
    let mut pending = resolve_targets(c, agents);
    pending.sort_by_key(|(_, r)| std::cmp::Reverse(r.as_ref().map_or(0, |r| r.depth)));
    let mut targets = Vec::with_capacity(pending.len());
    // Remove descendants and (for deletion) joiners before their creator.
    // The daemon still refuses every outstanding user outside this batch.
    while !pending.is_empty() {
        let next = pending
            .iter()
            .position(|(_, row)| {
                row.as_ref().ok().is_none_or(|a| {
                    !pending
                        .iter()
                        .filter_map(|(_, row)| row.as_ref().ok())
                        .any(|other| {
                            other.id != a.id
                                && (other.parent_id.as_ref() == Some(&a.id)
                                    || (!keep_workspace
                                        && creator_workspace(a).is_some_and(|ws| {
                                            other.workspace_id.as_ref() == Some(ws)
                                        })))
                        })
                })
            })
            .ok_or("removal dependencies are cyclic; stop and remove agents individually")?;
        targets.push(pending.remove(next));
    }
    each_target(c, targets, "removed", |c, a| {
        let creator = creator_workspace(a).is_some();
        let workspace = if creator && !keep_workspace {
            RemoveWorkspace::Forget
        } else {
            RemoveWorkspace::Keep
        };
        let r = c.remove(a.id.clone(), workspace).map_err(|e| {
            let mut message = e.to_string();
            // Add CLI guidance to known refusals, never retry with Keep.
            if workspace == RemoveWorkspace::Forget {
                if message.starts_with("workspace is still used by agent(s):") {
                    message.push_str("; remove its other users first to clean up, or pass --keep-workspace to retain it where allowed");
                } else if message.starts_with("workspace already forgotten;") {
                    message.push_str("; pass --keep-workspace to remove just the agent without touching source or cache, where retention is allowed");
                }
            }
            message
        })?;
        outln!("{}: removed", a.name);
        if creator
            && !r.workspace_forgotten
            && let Some(path) = r.workspace_path
        {
            outln!("Workspace kept at {}.", path.display());
            if workspace_in_use(c, r.workspace_id.as_ref()) == Ok(false) {
                outln!(
                    "Once no agent uses it and you've saved unmerged work, you can unregister it from its repo with `jj workspace forget {}`.",
                    r.jj_workspace.as_deref().unwrap_or("demi-<id>"),
                );
            }
        }
        Ok(())
    })
}

fn show(c: &mut Client, agent: String) -> Result<()> {
    let a = resolve(c, &agent)?;
    let mut entries = Vec::new();
    let mut unavailable = BTreeSet::new();
    let mut generation = None;
    let mut before = None;
    loop {
        let mut page = c.transcript(
            a.id.clone(),
            before,
            Some(demi_protocol::history::MAX_LIMIT),
        )?;
        if generation
            .replace(page.conversation_generation)
            .is_some_and(|g| g != page.conversation_generation)
        {
            return Err(
                "conversation changed during transcript export; no transcript printed".into(),
            );
        }
        page.transcript.entries.append(&mut entries);
        entries = page.transcript.entries;
        unavailable.extend(page.unavailable_launches);
        before = page.before;
        if before.is_none() {
            break;
        }
    }
    if !unavailable.is_empty() {
        let days = demi_daemon::config::logs_from_env()
            .map_or_else(|_| "N".into(), |l| l.retention_days.to_string());
        let session = match a.harness {
            demi_protocol::agent::HarnessId::Pi => "Pi's session file",
            _ => "the harness session file",
        };
        for n in unavailable {
            eprintln!(
                "launch {n}'s history is incomplete (log missing or damaged; retention {days} days). Check {session} for the original conversation."
            );
        }
    }
    for entry in entries {
        if let Some(line) = entry_line(&entry.update) {
            outln!("{line}");
        }
    }
    Ok(())
}

fn inbox(c: &mut Client) -> Result<()> {
    let names: HashMap<AgentId, String> = c.agents()?.into_iter().map(|r| (r.id, r.name)).collect();
    for r in c.requests(RequestsListParams::default())? {
        let (message, schema) = request_form(&r.body);
        let choices = match schema {
            Some(ElicitationPropertySchema::String(StringPropertySchema {
                enum_values: Some(options),
                ..
            })) => format!("  [{}]", options.join(" | ")),
            _ => String::new(),
        };
        outln!(
            "{}  {}  {}{choices}",
            r.id,
            names
                .get(&r.agent_id)
                .map_or(r.agent_id.0.as_str(), String::as_str),
            message.replace('\n', " ")
        );
    }
    Ok(())
}

fn answer(c: &mut Client, request: String, value: Option<String>, cancel: bool) -> Result<()> {
    let reqs = c.requests(RequestsListParams::default())?;
    let req = reqs
        .iter()
        .find(|r| r.id.0 == request)
        .ok_or_else(|| format!("no open request {request}"))?;
    let action = if cancel {
        ElicitationAction::Cancel
    } else {
        let value = value.unwrap_or_default();
        let (_, schema) = request_form(&req.body);
        let answer = if matches!(schema, Some(ElicitationPropertySchema::Boolean(_))) {
            match value.to_ascii_lowercase().as_str() {
                "y" | "yes" | "true" => ElicitationContentValue::Boolean(true),
                "n" | "no" | "false" => ElicitationContentValue::Boolean(false),
                _ => return Err("answer yes or no".into()),
            }
        } else {
            ElicitationContentValue::String(value)
        };
        ElicitationAcceptAction::new()
            .content(std::collections::BTreeMap::from([(
                "answer".to_owned(),
                answer,
            )]))
            .into()
    };
    let response = InteractionResponse::Elicitation(CreateElicitationResponse::new(action));
    let authority = if c.has_capability(AUTHORITY_CAPABILITY) {
        let target = c.agent(&req.agent_id)?.row;
        cli_response_fence(true, &target)
    } else {
        None
    };
    c.respond_cli(req.id.clone(), response, authority)?;
    Ok(())
}

/// The CLI still answers the existing single `answer` form only. It does not
/// turn permissions or future elicitation modes into a new interaction UI.
fn request_form(body: &RequestBody) -> (&str, Option<&ElicitationPropertySchema>) {
    match body {
        RequestBody::Elicitation(request) => {
            let schema = match &request.mode {
                ElicitationMode::Form(form) => form.requested_schema.properties.get("answer"),
                _ => None,
            };
            (&request.message, schema)
        }
        RequestBody::Permission(_) => ("", None),
    }
}

/// An agent by name (`w3`) or id prefix, as the daemon resolves it.
pub(super) fn resolve(c: &mut Client, who: &str) -> Result<AgentRow> {
    Ok(c.resolve(who)?)
}

/// Resolve only an exact full ID. This intentionally does not use `agents.resolve`,
/// whose name-first and ID-prefix behavior is retained for ordinary selectors.
pub(super) fn resolve_id(c: &mut Client, id: &str) -> Result<AgentRow> {
    c.agents()?
        .into_iter()
        .find(|agent| agent.id.0 == id)
        .ok_or_else(|| format!("no agent with id {id}"))
}

fn model_label(model: &ModelInfo) -> String {
    let label = model.name.as_deref().unwrap_or(&model.id);
    format!("{}/{} · {}", model.provider, model.id, label)
}

fn parse_mcp_selection(value: &str) -> McpSel {
    match value.trim() {
        "inherit" => McpSel::Inherit,
        "none" => McpSel::None,
        names => McpSel::Names(
            names
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
    }
}

/// The ls DIFF cell: blank when unchanged; stale marks an old diffstat.
fn diff_cell(r: &AgentRow) -> String {
    let diff = r
        .diffstat
        .as_ref()
        .filter(|d| d.files > 0)
        .map_or(String::new(), |d| format!("+{} -{}", d.added, d.removed));
    match (r.workspace_stale, diff.is_empty()) {
        (false, _) => diff,
        (true, true) => "stale".to_owned(),
        (true, false) => format!("{diff} stale"),
    }
}

pub(super) fn lifecycle(l: &Lifecycle) -> String {
    match l {
        Lifecycle::Stopped(StopReason::RateLimited { .. }) => "rate-limited".into(),
        Lifecycle::Parked { auto: Some(info) } => format!("auto-parked-{}m", info.idle_minutes),
        other => other.as_str().into(),
    }
}

fn status_label(r: &AgentRow) -> &'static str {
    // A failed agent never ran a turn; its initial status would mislead.
    match &r.lifecycle {
        Lifecycle::Failed { .. } => r.lifecycle.as_str(),
        _ => r.status.as_str(),
    }
}

/// Some agent row still uses workspace `ws_id`.
fn workspace_in_use(c: &mut Client, ws_id: Option<&WorkspaceId>) -> Result<bool> {
    let Some(ws_id) = ws_id else {
        return Ok(false);
    };
    Ok(c.agents()?
        .iter()
        .any(|r| r.workspace_id.as_ref() == Some(ws_id)))
}

/// Run every named agent in order, carrying on past failures. Resolve every
/// name first so removals cannot retarget a prefix; duplicates run once.
/// A single target's error is returned as is; several print failures and a count.
fn each_agent(
    c: &mut Client,
    agents: Vec<String>,
    verb: &str,
    each: impl FnMut(&mut Client, &AgentRow) -> Result<()>,
) -> Result<()> {
    let targets = resolve_targets(c, agents);
    each_target(c, targets, verb, each)
}

fn resolve_targets(c: &mut Client, agents: Vec<String>) -> Vec<(String, Result<AgentRow>)> {
    let (mut ids, mut unknown) = (HashSet::new(), HashSet::new());
    agents
        .into_iter()
        .map(|who| {
            let row = resolve(c, &who);
            (who, row)
        })
        .filter(|(who, row)| match row {
            Ok(row) => ids.insert(row.id.clone()),
            Err(_) => unknown.insert(who.clone()),
        })
        .collect()
}

fn each_target(
    c: &mut Client,
    targets: Vec<(String, Result<AgentRow>)>,
    verb: &str,
    mut each: impl FnMut(&mut Client, &AgentRow) -> Result<()>,
) -> Result<()> {
    if let [(_, row)] = targets.as_slice() {
        return each(c, row.as_ref().map_err(Clone::clone)?);
    }
    let mut failed = 0;
    for (who, row) in &targets {
        let done = match row {
            Ok(a) => each(c, a),
            Err(e) => Err(e.clone()),
        };
        if let Err(e) = done {
            failed += 1;
            eprintln!("{who}: not {verb}: {e}");
        }
    }
    if failed > 0 {
        return Err(format!("{failed} of {} agents not {verb}", targets.len()));
    }
    Ok(())
}

/// One readable line per transcript entry, retaining the CLI's text-only
/// output (non-text message chunks produce the same empty line as before).
fn entry_line(update: &SessionUpdate) -> Option<String> {
    let text = |chunk: &demi_protocol::acp::ContentChunk| match &chunk.content {
        ContentBlock::Text(text) => text.text.clone(),
        _ => String::new(),
    };
    Some(match update {
        SessionUpdate::UserMessageChunk(chunk) => format!("> {}", text(chunk)),
        SessionUpdate::AgentMessageChunk(chunk) => text(chunk),
        SessionUpdate::AgentThoughtChunk(chunk) => format!("(thinking) {}", text(chunk)),
        SessionUpdate::ToolCall(call) => {
            let status = match call.status {
                ToolCallStatus::Pending => "pending",
                ToolCallStatus::InProgress => "in_progress",
                ToolCallStatus::Completed => "completed",
                ToolCallStatus::Failed => "failed",
                _ => "pending",
            };
            format!("  {} [{status}]", call.title)
        }
        SessionUpdate::Notice(notice) => format!("! {}", notice.title),
        SessionUpdate::CompactionUpdate(_) => "-- compacted --".into(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use demi_protocol::agent::RunStatus;
    use serde_json::json;

    fn authority_fixture(handler: &str, revision: u64) -> AgentRow {
        serde_json::from_value(json!({
            "id": "worker-1", "name": "worker", "role": "worker",
            "parentId": "director-1",
            "projectAuthority": {
                "leadId": "lead-1", "directorId": "director-1",
                "revision": revision, "handler": handler
            },
            "depth": 1, "harness": "pi", "cwd": "/unused",
            "lifecycle": {"state": "running"}, "status": "idle", "openRequests": 0
        }))
        .unwrap()
    }

    fn unknown_authority_fixture() -> AgentRow {
        serde_json::from_value(json!({
            "id": "worker-1", "name": "worker", "role": "worker",
            "depth": 1, "harness": "pi", "cwd": "/unused",
            "lifecycle": {"state": "running"}, "status": "idle", "openRequests": 0
        }))
        .unwrap()
    }

    #[test]
    fn resume_receipts_keep_queued_semantics_and_mark_reboot_recovery() {
        assert_eq!(
            resume_status(true, true),
            "queued after reboot (previous writer verified stopped)"
        );
        assert_eq!(
            resume_status(true, false),
            "resumed after reboot (previous writer verified stopped)"
        );
        assert_eq!(resume_status(false, true), "queued");
        assert_eq!(resume_status(false, false), "resumed");
    }

    #[test]
    fn writer_confirmation_command_shell_quotes_the_unique_exact_name() {
        assert_eq!(shell_quote("My Director"), "'My Director'");
        assert_eq!(
            shell_quote("Director's work; echo unsafe"),
            "'Director'\\''s work; echo unsafe'"
        );
    }

    #[test]
    fn writer_confirmation_is_one_target_and_requires_the_capability() {
        assert!(validate_writer_confirmation(false, 1, true).is_ok());
        assert!(validate_writer_confirmation(false, 0, true).is_err());
        assert!(validate_writer_confirmation(false, 2, true).is_err());
        assert!(validate_writer_confirmation(true, 0, true).is_err());
        let error = validate_writer_confirmation(false, 1, false).unwrap_err();
        assert!(error.contains(WRITER_REVIEW_CAPABILITY));
    }

    #[test]
    fn native_send_fences_the_exact_owner_row_and_refuses_handed_back_projects() {
        let owner = authority_fixture("owner", 7);
        assert_eq!(
            cli_send_authority(true, false, &owner).unwrap(),
            Some(AuthorityFence {
                lead_id: AgentId::from("lead-1"),
                revision: 7,
            })
        );
        assert_eq!(owner.id, AgentId::from("worker-1"));

        let handed_back = authority_fixture("director", 8);
        let error = cli_send_authority(true, false, &handed_back).unwrap_err();
        assert!(error.contains("Space p h to take over"));
        assert!(
            cli_send_authority(true, false, &authority_fixture("director", 0))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn native_send_fences_delegated_rows_only_with_live_negotiation() {
        for revision in [0, 8] {
            let delegated = authority_fixture("director", revision);
            assert_eq!(
                cli_send_authority(true, true, &delegated).unwrap(),
                Some(AuthorityFence {
                    lead_id: AgentId::from("lead-1"),
                    revision
                })
            );
            assert!(cli_send_authority(false, true, &delegated).is_err());
        }
    }

    #[test]
    fn live_cli_send_distinguishes_lost_receipt_from_no_effect() {
        let lost = CallError::message("connection closed");
        assert_eq!(
            cli_send_error("worker", true, lost.clone()),
            "worker: send not confirmed; check the conversation before retrying: connection closed"
        );
        assert_eq!(cli_send_error("worker", false, lost), "connection closed");
        let not_attempted = CallError::not_attempted("unusable connection");
        assert_eq!(
            cli_send_error("worker", true, not_attempted),
            "unusable connection"
        );
    }

    #[test]
    fn native_send_preserves_legacy_semantics_without_authority_evidence() {
        let transferred_owner = authority_fixture("owner", 4);
        assert!(cli_send_authority(false, false, &transferred_owner).is_err());
        assert!(
            cli_send_authority(true, false, &transferred_owner)
                .unwrap()
                .is_some()
        );
        assert!(
            cli_send_authority(false, false, &unknown_authority_fixture())
                .unwrap()
                .is_none()
        );
        assert!(
            cli_send_authority(false, false, &authority_fixture("director", 0))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn answer_once_fences_observed_authority_across_revisions() {
        for handler in ["owner", "director"] {
            assert_eq!(
                cli_response_fence(true, &authority_fixture(handler, 11)),
                Some(AuthorityFence {
                    lead_id: AgentId::from("lead-1"),
                    revision: 11,
                })
            );
        }
        assert_eq!(
            cli_response_fence(true, &authority_fixture("director", 0)),
            Some(AuthorityFence {
                lead_id: AgentId::from("lead-1"),
                revision: 0,
            })
        );
        assert!(cli_response_fence(false, &authority_fixture("owner", 11)).is_none());
    }

    #[test]
    fn lifecycle_labels_preserve_cli_overrides_and_plain_states() {
        for (wire, expected) in [
            (json!({"state": "running"}), "running"),
            (
                json!({"state": "parked", "auto": {"idleMinutes": 20, "at": 42}}),
                "auto-parked-20m",
            ),
            (
                json!({"state": "stopped", "reason": "rate_limited"}),
                "rate-limited",
            ),
        ] {
            let state = serde_json::from_value(wire).unwrap();
            assert_eq!(lifecycle(&state), expected);
        }
    }

    #[test]
    fn list_status_labels_preserve_wire_names_and_failed_override() {
        let mut row: AgentRow = serde_json::from_value(json!({
            "id": "A1", "name": "worker", "role": "worker", "depth": 1,
            "harness": "pi", "cwd": "/unused", "lifecycle": {"state": "running"},
            "status": "idle", "openRequests": 0
        }))
        .unwrap();
        row.status = RunStatus::WaitingInput;
        assert_eq!(status_label(&row), "waiting_input");
        row.lifecycle = Lifecycle::Failed {
            message: "spawn failed".into(),
        };
        assert_eq!(status_label(&row), "failed");
    }

    #[test]
    fn typed_transcript_lines_preserve_text_nontext_and_tool_labels() {
        for (kind, expected) in [
            ("user_message_chunk", "> body"),
            ("agent_thought_chunk", "(thinking) body"),
        ] {
            let update = serde_json::from_value(
                json!({"sessionUpdate":kind, "content":{"type":"text", "text":"body"}}),
            )
            .unwrap();
            assert_eq!(entry_line(&update), Some(expected.to_owned()));
        }
        let image = serde_json::from_value(json!({
            "sessionUpdate":"agent_message_chunk",
            "content":{"type":"image", "data":"", "mimeType":"image/png"}
        }))
        .unwrap();
        assert_eq!(entry_line(&image), Some(String::new()));
        let tool = serde_json::from_value(json!({
            "sessionUpdate":"tool_call", "toolCallId":"T1", "title":"read", "status":"failed"
        }))
        .unwrap();
        assert_eq!(entry_line(&tool), Some("  read [failed]".to_owned()));
    }
}
