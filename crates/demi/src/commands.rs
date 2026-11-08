//! Human-facing CLI handlers. Typed wire operations live in client::api.

use std::collections::{BTreeSet, HashMap, HashSet};

use demi_daemon::util::Result;

use demi_protocol::acp::{
    ContentBlock, CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction,
    ElicitationContentValue, ElicitationMode, SessionUpdate, ToolCallStatus,
};
use demi_protocol::agent::{
    AgentRow, Lifecycle, McpSel, Role, SpawnSpec, StopReason, WorkspaceReq,
};
use demi_protocol::control::{CompactParams, ConfigureParams, ModelInfo};
use demi_protocol::daemon::{
    Disposition, RequestsListParams, RespondParams, SendMode, SendParams, StopMode, StopParams,
};
use demi_protocol::history::{RemoveParams, RemoveWorkspace, TranscriptParams};
use demi_protocol::ids::{AgentId, WorkspaceId};
use demi_protocol::interaction::{InteractionResponse, RequestBody};
use demi_protocol::workspace::{ForgetWorkspaceParams, KeptEdits, WorkspaceParams};
use serde_json::Value;

use super::{Client, Cmd, DirectorAction, Dispatch};

#[cfg(test)]
mod tests {
    use super::*;
    use demi_protocol::agent::RunStatus;
    use serde_json::json;

    #[test]
    fn lifecycle_labels_preserve_cli_overrides_and_plain_states() {
        for (wire, expected) in [
            (json!({"state": "queued"}), "queued"),
            (json!({"state": "starting"}), "starting"),
            (json!({"state": "running"}), "running"),
            (json!({"state": "parked"}), "parked"),
            (
                json!({"state": "parked", "auto": {"idleMinutes": 20, "at": 42}}),
                "auto-parked-20m",
            ),
            (json!({"state": "stopped", "reason": "user"}), "stopped"),
            (
                json!({"state": "stopped", "reason": "rate_limited"}),
                "rate-limited",
            ),
            (
                json!({"state": "stopped", "reason": "rate_limited", "resetsAt": 123}),
                "rate-limited",
            ),
            (json!({"state": "attached"}), "attached"),
            (json!({"state": "exited"}), "exited"),
            (json!({"state": "interrupted"}), "interrupted"),
            (
                json!({"state": "interrupted", "reason": "exit 1\nmore"}),
                "interrupted",
            ),
            (
                json!({"state": "failed", "message": "spawn failed"}),
                "failed",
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
        for (status, expected) in [
            (RunStatus::Starting, "starting"),
            (RunStatus::Idle, "idle"),
            (RunStatus::Thinking, "thinking"),
            (RunStatus::Tool, "tool"),
            (RunStatus::WaitingInput, "waiting_input"),
            (RunStatus::Compacting, "compacting"),
            (RunStatus::Retrying, "retrying"),
            (RunStatus::RateLimited, "rate_limited"),
            (RunStatus::Error, "error"),
        ] {
            row.status = status;
            row.lifecycle = Lifecycle::Running;
            assert_eq!(status_label(&row), expected);
            row.lifecycle = Lifecycle::Failed {
                message: "spawn failed".into(),
            };
            assert_eq!(status_label(&row), "failed");
        }
    }

    #[test]
    fn typed_transcript_lines_preserve_text_nontext_and_tool_labels() {
        for (content, text) in [
            (json!({"type":"text", "text":"body"}), "body"),
            (
                json!({"type":"image", "data":"", "mimeType":"image/png"}),
                "",
            ),
        ] {
            for (kind, expected) in [
                ("user_message_chunk", format!("> {text}")),
                ("agent_message_chunk", text.to_owned()),
                ("agent_thought_chunk", format!("(thinking) {text}")),
            ] {
                let update =
                    serde_json::from_value(json!({"sessionUpdate":kind, "content":content}))
                        .unwrap();
                assert_eq!(entry_line(&update), Some(expected));
            }
        }
        for status in ["pending", "in_progress", "completed", "failed"] {
            let update = serde_json::from_value(json!({
                "sessionUpdate":"tool_call", "toolCallId":"T1", "title":"read", "status":status
            }))
            .unwrap();
            assert_eq!(entry_line(&update), Some(format!("  read [{status}]")));
        }
    }
}

const NAME_MIN_WIDTH: usize = 10;
const STATE_MIN_WIDTH: usize = 13;
const DIFF_MIN_WIDTH: usize = 11;
const STATUS_WIDTH: usize = 13;
const CONTEXT_WIDTH: usize = 5;
const COST_WIDTH: usize = 8;
const REQUESTS_WIDTH: usize = 3;
/// The largest page accepted by transcript.get (DESIGN §5).
const SHOW_PAGE_LIMIT: usize = 1000;

pub(super) fn command(c: &mut Client, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Director {
            action: DirectorAction::New,
        } => director_new(c),
        Cmd::Dispatch(d) => dispatch(c, d),
        Cmd::Ls { json } => list(c, json),
        Cmd::Send {
            agent,
            follow_up,
            steer,
            text,
        } => send(c, agent, follow_up, steer, text),
        Cmd::Compact {
            agent,
            instructions,
        } => compact(c, agent, instructions),
        Cmd::Model { agent, model } => selection(c, agent, Selection::Model, model),
        Cmd::Thinking { agent, level } => selection(c, agent, Selection::Thinking, level),
        Cmd::Interrupt { agents } => each_agent(c, agents, "interrupted", interrupt),
        Cmd::Stop { agents, kill } => each_agent(c, agents, "stopped", |c, a| stop(c, a, kill)),
        Cmd::Resume { agents, all } => resume(c, agents, all),
        Cmd::Remove {
            agents,
            forget_workspace,
        } => remove(c, agents, forget_workspace),
        Cmd::Show { agent } => show(c, agent),
        Cmd::Diff { agent } => diff(c, agent),
        Cmd::Forget { agents, delete_dir } => {
            each_agent(c, agents, "forgotten", |c, a| forget(c, a, delete_dir))
        }
        Cmd::Inbox => inbox(c),
        Cmd::Answer {
            request,
            value,
            cancel,
        } => answer(c, request, value, cancel),
        Cmd::Tui | Cmd::Attach { .. } | Cmd::Daemon { .. } | Cmd::Notify { .. } => {
            unreachable!("handled before connecting")
        }
    }
}

fn director_new(c: &mut Client) -> Result<()> {
    let result = c.director_new()?;
    outln!("{}  {} (fresh director session)", result.name, result.id);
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
        workspace: (d.isolated || d.base.is_some())
            .then_some(WorkspaceReq::Isolated { base: d.base }),
        mcp: d.mcp.as_deref().map(parse_mcp_selection),
        env: Default::default(),
        limits: None,
        no_queue: d.no_queue,
    };
    let r = c.spawn(spec)?;
    outln!("{}  {}", r.name, r.id);
    Ok(())
}

fn list(c: &mut Client, json: bool) -> Result<()> {
    let rows = rows(c)?;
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
        if let Some(notice) = &r.workspace_notice {
            notices.push((r.name.clone(), notice.clone()));
        }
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
    let result = c.send(SendParams {
        id: a.id,
        text: text.join(" "),
        mode,
        origin: None,
    })?;
    let label = match result {
        Disposition::Sent => "sent",
        Disposition::Relaunched => "relaunched",
        Disposition::Queued => "queued",
    };
    outln!("{}: {label}", a.name);
    Ok(())
}

fn compact(c: &mut Client, agent: String, instructions: Vec<String>) -> Result<()> {
    let a = resolve(c, &agent)?;
    let instructions = (!instructions.is_empty()).then(|| instructions.join(" "));
    let result = c.compact(CompactParams {
        id: a.id,
        instructions,
    })?;
    let before = result
        .tokens_before
        .map_or_else(|| "unknown".into(), |n| n.to_string());
    let after = result
        .estimated_tokens_after
        .map_or_else(|| "unknown".into(), |n| n.to_string());
    outln!(
        "{}: compacted ({before} tokens before; ~{after} after)",
        a.name
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Selection {
    Model,
    Thinking,
}

impl Selection {
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Model => ("model", "thinking"),
            Self::Thinking => ("thinking", "model"),
        }
    }
}

fn selection(
    c: &mut Client,
    agent: String,
    selection: Selection,
    value: Option<String>,
) -> Result<()> {
    let a = resolve(c, &agent)?;
    if let Some(value) = value {
        let (model, thinking) = match selection {
            Selection::Model => (Some(value), None),
            Selection::Thinking => (None, Some(value)),
        };
        let result = c.configure(ConfigureParams {
            id: a.id,
            model,
            thinking,
        })?;
        let (value, other) = match selection {
            Selection::Model => (result.model, result.thinking),
            Selection::Thinking => (result.thinking, result.model),
        };
        let (label, other_label) = selection.labels();
        let other = other
            .as_deref()
            .map_or(String::new(), |v| format!(" · {other_label} {v}"));
        outln!(
            "{}: {label} {}{other}",
            a.name,
            value.as_deref().unwrap_or("unchanged")
        );
    } else {
        let result = c.models(&a.id)?;
        match selection {
            Selection::Model => {
                if let Some(current) = result.current_model {
                    outln!("{}: current model {current}", a.name);
                }
                for model in result.models {
                    outln!("  {}", model_label(&model));
                }
            }
            Selection::Thinking => {
                outln!(
                    "{}: thinking {}",
                    a.name,
                    result.thinking.as_deref().unwrap_or("unknown")
                );
                outln!("  {}", result.thinking_levels.join(" · "));
            }
        }
    }
    Ok(())
}

fn interrupt(c: &mut Client, a: &AgentRow) -> Result<()> {
    for text in c.interrupt(&a.id)?.cleared {
        outln!("{}: cleared from the queue: {text}", a.name);
    }
    outln!("{}: interrupted", a.name);
    Ok(())
}

fn stop(c: &mut Client, a: &AgentRow, kill: bool) -> Result<()> {
    c.stop(StopParams {
        id: a.id.clone(),
        mode: if kill { StopMode::Kill } else { StopMode::Park },
    })?;
    // Keep the CLI's listing-based post-action lookup (the TUI uses get).
    let now = resolve(c, &a.id.0)?;
    outln!("{}: {}", a.name, lifecycle(&now.lifecycle));
    Ok(())
}

fn resume(c: &mut Client, agents: Vec<String>, all: bool) -> Result<()> {
    if !all {
        return each_agent(c, agents, "resumed", resume_one);
    }
    let rows = rows(c)?;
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
        outln!("no interrupted agents");
    }
    // --all reports a counted refusal even for a single target. A successful
    // resume followed by a failed refresh used to abort immediately: retain
    // that distinction rather than treating the refresh as a refusal.
    each_target(c, targets, "resumed", false, |c, a| {
        c.resume(&a.id).map_err(TargetFailure::Continue)?;
        resumed_line(c, a).map_err(TargetFailure::Abort)
    })
}

fn resume_one(c: &mut Client, a: &AgentRow) -> Result<()> {
    c.resume(&a.id)?;
    resumed_line(c, a)
}

fn resumed_line(c: &mut Client, a: &AgentRow) -> Result<()> {
    let now = resolve(c, &a.id.0)?;
    outln!(
        "{}: {}",
        a.name,
        if now.lifecycle == Lifecycle::Queued {
            "queued"
        } else {
            "resumed"
        }
    );
    Ok(())
}

fn remove(c: &mut Client, mut agents: Vec<String>, forget_workspace: bool) -> Result<()> {
    // Leaf first, since a parent is refused while its children remain.
    let all = rows(c)?;
    agents.sort_by_key(|who| std::cmp::Reverse(resolve_in(&all, who).map_or(0, |r| r.depth)));
    // A workspace shared within the batch is forgotten by its last
    // remover: the daemon refuses while another agent, even a parked
    // one, still uses it.
    let mut pending: Vec<_> = agents
        .iter()
        .map(|who| resolve_in(&all, who).ok().and_then(|r| r.workspace_id))
        .collect();
    pending.reverse();
    each_agent(c, agents, "removed", |c, a| {
        if let Some(i) = pending.iter().rposition(|w| *w == a.workspace_id) {
            pending.remove(i);
        }
        let forget =
            forget_workspace && !(a.workspace_id.is_some() && pending.contains(&a.workspace_id));
        let r = c.remove(RemoveParams {
            id: a.id.clone(),
            workspace: if forget {
                RemoveWorkspace::Forget
            } else {
                RemoveWorkspace::Keep
            },
        })?;
        outln!("{}: removed", a.name);
        kept_edits_line(&a.name, r.kept_edits.as_ref());
        if !r.workspace_forgotten
            && let Some(path) = r.workspace_path
            && !workspace_in_use(c, r.workspace_id.as_ref())?
        {
            outln!(
                "Workspace kept at {}; forget it from its repo with `jj workspace forget {}`. Next time, run `demi forget {}` before `demi remove`.",
                path.display(),
                r.jj_workspace.as_deref().unwrap_or("demi-<id>"),
                a.name
            );
        }
        Ok(())
    })
}

fn show(c: &mut Client, agent: String) -> Result<()> {
    let a = resolve(c, &agent)?;
    let mut entries = Vec::new();
    let mut unavailable = BTreeSet::new();
    let mut before = None;
    loop {
        let mut page = c.transcript(TranscriptParams {
            id: a.id.clone(),
            limit: Some(SHOW_PAGE_LIMIT),
            before,
        })?;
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
                "launch {n}'s log expired after {days} days (logs.retention_days); {session} still has it"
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

fn diff(c: &mut Client, agent: String) -> Result<()> {
    let a = resolve(c, &agent)?;
    let diff = c.workspace_diff(WorkspaceParams { id: a.id })?;
    match diff.as_str() {
        "" => outln!("(no changes)"),
        diff => out!("{diff}"),
    }
    Ok(())
}

fn forget(c: &mut Client, a: &AgentRow, delete_dir: bool) -> Result<()> {
    let result = c.workspace_forget(ForgetWorkspaceParams {
        id: a.id.clone(),
        delete_dir,
    })?;
    if delete_dir {
        outln!("{}: forgotten; directory deleted", a.name);
    } else {
        outln!(
            "{}: forgotten; directory kept at {}",
            a.name,
            result.path.display()
        );
    }
    kept_edits_line(&a.name, result.kept_edits.as_ref());
    cache_warning_line(&a.name, result.cache_warning.as_deref());
    Ok(())
}

fn inbox(c: &mut Client) -> Result<()> {
    let names: HashMap<AgentId, String> = rows(c)?.into_iter().map(|r| (r.id, r.name)).collect();
    for r in c.requests(RequestsListParams::default())? {
        let (message, schema) = request_form(&r.body);
        let choices = schema["enum"]
            .as_array()
            .map(|o| {
                let options: Vec<&str> = o.iter().filter_map(Value::as_str).collect();
                format!("  [{}]", options.join(" | "))
            })
            .unwrap_or_default();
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
        let answer = if schema["type"] == "boolean" {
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
    c.respond(RespondParams {
        request_id: req.id.clone(),
        response: InteractionResponse::Elicitation(CreateElicitationResponse::new(action)),
    })?;
    Ok(())
}

/// The CLI still answers the existing single `answer` form only. It does not
/// turn permissions or future elicitation modes into a new interaction UI.
fn request_form(body: &RequestBody) -> (&str, Value) {
    match body {
        RequestBody::Elicitation(request) => {
            let schema = match &request.mode {
                ElicitationMode::Form(form) => {
                    serde_json::to_value(form.requested_schema.properties.get("answer"))
                        .expect("answer schema serializes")
                }
                _ => Value::Null,
            };
            (&request.message, schema)
        }
        RequestBody::Permission(_) => ("", Value::Null),
    }
}

fn rows(c: &mut Client) -> Result<Vec<AgentRow>> {
    c.agents()
}

/// An agent by name (`w3`) or id prefix.
pub(super) fn resolve(c: &mut Client, who: &str) -> Result<AgentRow> {
    resolve_in(&rows(c)?, who)
}

fn resolve_in(rows: &[AgentRow], who: &str) -> Result<AgentRow> {
    if let Some(row) = rows.iter().find(|r| r.name == who) {
        return Ok(row.clone());
    }
    let up = who.to_ascii_uppercase();
    let hits: Vec<_> = rows.iter().filter(|r| r.id.0.starts_with(&up)).collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!("no agent named {who}")),
        _ => Err(format!("{who} matches {} agents", hits.len())),
    }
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

fn cache_warning_line(name: &str, warning: Option<&str>) {
    if let Some(w) = warning {
        eprintln!("{name}: warning: {w}; delete it by hand if you want the space back");
    }
}

fn kept_edits_line(name: &str, kept: Option<&KeptEdits>) {
    let Some(kept) = kept else {
        return;
    };
    let commit = &kept.commit;
    outln!(
        "{name}: its workspace was stale; unsaved edits ({}) were kept in commit {commit}. Restore what you want from it (`jj restore --from {commit} <files>`, whole files) or `jj abandon {commit}`.",
        kept.files.join(", ")
    );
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
    Ok(rows(c)?
        .iter()
        .any(|r| r.workspace_id.as_ref() == Some(ws_id)))
}

/// Run every named agent in order, carrying on past failures. Resolve against
/// one listing first so removals cannot retarget a prefix; duplicates run once.
/// A single target's error is returned as is; several print failures and a count.
fn each_agent(
    c: &mut Client,
    agents: Vec<String>,
    verb: &str,
    mut each: impl FnMut(&mut Client, &AgentRow) -> Result<()>,
) -> Result<()> {
    let rows = rows(c)?;
    let (mut ids, mut unknown) = (HashSet::new(), HashSet::new());
    let targets = agents
        .into_iter()
        .map(|who| {
            let row = resolve_in(&rows, &who);
            (who, row)
        })
        .filter(|(who, row)| match row {
            Ok(row) => ids.insert(row.id.clone()),
            Err(_) => unknown.insert(who.clone()),
        })
        .collect();
    each_target(c, targets, verb, true, |c, a| {
        each(c, a).map_err(TargetFailure::Continue)
    })
}

enum TargetFailure {
    Continue(String),
    /// Resume --all historically aborts on a failed post-resume refresh.
    Abort(String),
}

fn each_target(
    c: &mut Client,
    targets: Vec<(String, Result<AgentRow>)>,
    verb: &str,
    single_direct: bool,
    mut each: impl FnMut(&mut Client, &AgentRow) -> std::result::Result<(), TargetFailure>,
) -> Result<()> {
    if single_direct && let [(_, row)] = targets.as_slice() {
        return each(c, row.as_ref().map_err(Clone::clone)?).map_err(|e| match e {
            TargetFailure::Continue(e) | TargetFailure::Abort(e) => e,
        });
    }
    let mut failed = 0;
    for (who, row) in &targets {
        let done = match row {
            Ok(a) => each(c, a),
            Err(e) => Err(TargetFailure::Continue(e.clone())),
        };
        match done {
            Ok(()) => {}
            Err(TargetFailure::Abort(e)) => return Err(e),
            Err(TargetFailure::Continue(e)) => {
                failed += 1;
                eprintln!("{who}: not {verb}: {e}");
            }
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
