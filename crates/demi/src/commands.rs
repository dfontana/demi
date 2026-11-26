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
use demi_protocol::cache::{CacheEntry, CacheListResult, CachePruneParams};
use demi_protocol::control::{CompactParams, ConfigureParams, ModelInfo};
use demi_protocol::daemon::{
    DirectorCreateParams, Disposition, RequestsListParams, RespondParams, SendMode, SendParams,
    StopMode, StopParams,
};
use demi_protocol::history::{RemoveParams, RemoveWorkspace, TranscriptParams};
use demi_protocol::ids::{AgentId, WorkspaceId};
use demi_protocol::interaction::{InteractionResponse, RequestBody};
use demi_protocol::workspace::{ForgetWorkspaceParams, KeptEdits};

use super::{CacheAction, CacheCmd, Client, Cmd, DirectorAction, Dispatch};

const NAME_MIN_WIDTH: usize = 10;
const STATE_MIN_WIDTH: usize = 13;
const DIFF_MIN_WIDTH: usize = 11;
const STATUS_WIDTH: usize = 13;
const CONTEXT_WIDTH: usize = 5;
const COST_WIDTH: usize = 8;
const REQUESTS_WIDTH: usize = 3;

pub(super) fn command(c: &mut Client, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Director {
            action: DirectorAction::New,
        } => director_new(c),
        Cmd::Director {
            action: DirectorAction::Create { name, task },
        } => {
            let result = c.director_create(DirectorCreateParams {
                name,
                task,
                repo_keys: Vec::new(),
            })?;
            outln!("{}  {} (independent director)", result.name, result.id);
            Ok(())
        }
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
        Cmd::Model {
            agent,
            model: value,
        } => model(c, agent, value),
        Cmd::Thinking { agent, level } => thinking(c, agent, level),
        Cmd::Interrupt { agents } => each_agent(c, agents, "interrupted", interrupt),
        Cmd::Dequeue { agents } => each_agent(c, agents, "dequeued", dequeue),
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
        Cmd::Cache(cache) => cache_command(c, cache),
        Cmd::Review(review) => super::review::command(c, review),
        Cmd::RepoBoard(read) => super::repo_board::read(c, read),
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

fn cache_command(c: &mut Client, command: CacheCmd) -> Result<()> {
    match command.action {
        CacheAction::List { json } => cache_list(c, json),
        CacheAction::Prune {
            scope_id,
            apply,
            json,
        } => cache_prune(c, scope_id, apply, json),
    }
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
            "Run `demi cache prune {} --apply` to remove it.",
            result.entry.scope_id
        );
    }
    outln!("  checkout (kept): {}", result.entry.source_root.display());
    Ok(())
}

fn print_cache_conditions(entry: &CacheEntry) {
    if entry.pending {
        outln!("  prune intent is pending; retry with --apply to finish it");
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

fn print_json(value: &impl serde::Serialize) -> Result<()> {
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
    let result = c.configure(ConfigureParams {
        id: a.id,
        model: Some(model),
        thinking: None,
    })?;
    configured(
        &a.name,
        ("model", result.model),
        ("thinking", result.thinking),
    );
    Ok(())
}

fn thinking(c: &mut Client, agent: String, level: Option<String>) -> Result<()> {
    let a = resolve(c, &agent)?;
    let Some(level) = level else {
        let result = c.models(&a.id)?;
        outln!(
            "{}: thinking {}",
            a.name,
            result.thinking.as_deref().unwrap_or("unknown")
        );
        outln!("  {}", result.thinking_levels.join(" · "));
        return Ok(());
    };
    let result = c.configure(ConfigureParams {
        id: a.id,
        model: None,
        thinking: Some(level),
    })?;
    configured(
        &a.name,
        ("thinking", result.thinking),
        ("model", result.model),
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
    for text in c.interrupt(&a.id)?.cleared {
        outln!("{}: cleared from the queue: {text}", a.name);
    }
    outln!("{}: interrupted", a.name);
    Ok(())
}

fn dequeue(c: &mut Client, a: &AgentRow) -> Result<()> {
    for text in c.dequeue(&a.id)?.cleared {
        outln!("{}: cleared from the queue: {text}", a.name);
    }
    outln!("{}: dequeued", a.name);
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
    each_target(c, targets, "resumed", resume_one)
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

fn remove(c: &mut Client, agents: Vec<String>, forget_workspace: bool) -> Result<()> {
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
                                    || (forget_workspace
                                        && other.workspace_creator.as_ref() == Some(&a.id)))
                        })
                })
            })
            .ok_or("removal dependencies are cyclic; stop and remove agents individually")?;
        targets.push(pending.remove(next));
    }
    each_target(c, targets, "removed", |c, a| {
        let creator = a.workspace_creator.as_ref() == Some(&a.id);
        // Ask the daemon to prove legacy isolated ownership; only it can
        // distinguish an original creator from an ambiguous or joined row.
        let unknown_creator = a.workspace_id.is_some() && a.workspace_creator.is_none();
        let forget = forget_workspace && (creator || unknown_creator);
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
        if creator
            && !r.workspace_forgotten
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
            limit: Some(demi_protocol::history::MAX_LIMIT),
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
    let diff = c.workspace_diff(&a.id)?;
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
    c.respond(RespondParams {
        request_id: req.id.clone(),
        response: InteractionResponse::Elicitation(CreateElicitationResponse::new(action)),
    })?;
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
        eprintln!("{name}: warning: {w}; inspect with `demi cache list` before retrying");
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
