//! Owner-private management lane. Nothing here publishes an event, reads a
//! session file, starts a writer, or replays an RPC on reconnection.
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use demi_protocol::panel::*;
use demi_protocol::{control::AgentCommand, ids::AgentId};
use tokio::sync::{mpsc, oneshot};

#[cfg(test)]
mod tests;
use crate::{
    agent::Cmd,
    daemon::Daemon,
    util::{Result, ulid},
    writer,
};

const TIMEOUT: Duration = Duration::from_secs(2);
const SESSION_TTL: Duration = Duration::from_secs(300);
const PLAN_TTL: Duration = Duration::from_secs(30);
pub(crate) const MAX_PENDING: usize = 8;

#[derive(Default)]
struct Controller {
    gone: bool,
    instance: Option<(AgentId, String)>,
}
#[derive(Clone, Default)]
pub(crate) struct Life(Arc<Mutex<Controller>>);
impl Life {
    pub(crate) fn close(&self, id: &AgentId, instance: &str) -> bool {
        let mut c = self.0.lock().unwrap();
        c.instance
            .take_if(|(a, i)| a == id && i == instance)
            .is_some()
    }
    pub(crate) fn disconnect(&self) {
        let mut c = self.0.lock().unwrap();
        c.gone = true;
        c.instance = None;
    }
    fn bind(&self, id: &AgentId, instance: &str) -> bool {
        let mut c = self.0.lock().unwrap();
        if c.gone {
            return false;
        }
        c.instance = Some((id.clone(), instance.into()));
        true
    }
}
#[derive(Clone)]
struct Ticket {
    life: Life,
    binding: (AgentId, String),
}
#[derive(Clone)]
pub(crate) struct Pending(Arc<Mutex<Option<oneshot::Sender<PanelReply>>>>);
impl Pending {
    fn new(tx: oneshot::Sender<PanelReply>) -> Self {
        Self(Arc::new(Mutex::new(Some(tx))))
    }
    pub(crate) fn is_closed(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|tx| tx.is_closed())
    }
    pub(crate) fn send(&self, reply: PanelReply) {
        if let Some(tx) = self.0.lock().unwrap().take() {
            let _ = tx.send(reply);
        }
    }
}
pub(crate) struct Query {
    pub wire: BridgePanelCall,
    pub reply: Pending,
    ticket: Option<Ticket>,
    pub fence: Option<WireFence>,
}
impl Query {
    fn new(
        wire: BridgePanelCall,
        reply: oneshot::Sender<PanelReply>,
        ticket: Option<Ticket>,
    ) -> Self {
        Self {
            wire,
            reply: Pending::new(reply),
            ticket,
            fence: None,
        }
    }
}

/// The intent is armed before admission to the bridge queue. Dropping any
/// *unwritten* queue entry is positive no-send evidence; once even one byte
/// went onto the live socket only settlement or writer proof releases it.
pub(crate) struct WireFence {
    d: Arc<Daemon>,
    target: Target,
    job: String,
    ticket: Ticket,
    reply: Pending,
    written: bool,
}
impl Drop for WireFence {
    fn drop(&mut self) {
        if !self.written {
            let _ = finish(&self.d, &self.target, &self.job);
            self.reply.send(refused(PanelRefusal::Stale));
        }
    }
}
impl WireFence {
    /// None = no write was attempted. Locks encompass the first actual
    /// nonblocking write only, never a wait for socket capacity.
    pub(crate) fn first_write(
        &mut self,
        write: impl FnOnce() -> std::io::Result<usize>,
    ) -> Option<std::io::Result<usize>> {
        self.try_first(self.d.rpc_live(&self.target.agent).unwrap_or(false), write)
    }
    fn try_first(
        &mut self,
        live: bool,
        write: impl FnOnce() -> std::io::Result<usize>,
    ) -> Option<std::io::Result<usize>> {
        let c = self.ticket.life.0.lock().unwrap();
        let hub = self.d.panels.0.lock().unwrap();
        if hub.closing
            || c.gone
            || c.instance.as_ref() != Some(&self.ticket.binding)
            || self.reply.is_closed()
            || hub
                .bridges
                .get(&self.target.agent)
                .is_none_or(|t| t.epoch != self.target.epoch || t.revoked)
            || !live
        {
            return None;
        }
        let result = write();
        self.written = result.as_ref().is_ok_and(|n| *n > 0);
        Some(result)
    }
}

#[derive(Clone)]
pub(crate) struct Target {
    pub agent: AgentId,
    pub launch: u32,
    epoch: String,
    revoked: bool,
    tx: mpsc::Sender<Query>,
}

type Intent = (AgentId, u32, String);
#[derive(Default)]
struct State {
    closing: bool,
    bridges: HashMap<AgentId, Target>,
    // Only spellings actually advertised by this target in this daemon lifetime.
    discovered: HashMap<AgentId, BTreeSet<String>>,
    // None means the registry has not been checked in this daemon lifetime.
    intent: Option<Option<Intent>>,
}
pub(crate) struct Hub(Mutex<State>, Arc<tokio::sync::Semaphore>);
impl Default for Hub {
    fn default() -> Self {
        Self(Mutex::default(), Arc::new(tokio::sync::Semaphore::new(16)))
    }
}

pub(crate) struct Registration {
    d: Arc<Daemon>,
    pub target: Target,
}
impl Drop for Registration {
    fn drop(&mut self) {
        let mut s = self.d.panels.0.lock().unwrap();
        if s.bridges
            .get(&self.target.agent)
            .is_some_and(|t| t.epoch == self.target.epoch)
        {
            s.bridges.remove(&self.target.agent);
        }
    }
}
impl Hub {
    pub(crate) fn check_prompt(&self, agent: &AgentId, text: &str) -> Result<()> {
        let Some(name) = text
            .trim_start()
            .strip_prefix('/')
            .and_then(|s| s.split_whitespace().next())
        else {
            return Ok(());
        };
        if self
            .0
            .lock()
            .unwrap()
            .discovered
            .get(agent)
            .is_some_and(|names| names.contains(name))
        {
            return Err(
                "native panel invocation is owner-TUI only; use the slash picker or attach".into(),
            );
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn test_discovered(&self, agent: &AgentId) {
        self.0
            .lock()
            .unwrap()
            .discovered
            .entry(agent.clone())
            .or_default()
            .insert("inventory".into());
    }
    pub(crate) fn register(
        d: &Arc<Daemon>,
        agent: &AgentId,
        launch: Option<u32>,
    ) -> Option<(Registration, mpsc::Receiver<Query>)> {
        if d.reg.is_lightweight_lead(agent).ok()? {
            return None;
        }
        let mut s = d.panels.0.lock().unwrap();
        s.bridges.remove(agent);
        if s.closing {
            return None;
        }
        let launch = launch.filter(|l| *l > 0)?;
        let (tx, rx) = mpsc::channel(MAX_PENDING);
        let target = Target {
            agent: agent.clone(),
            launch,
            epoch: ulid(),
            revoked: false,
            tx,
        };
        s.bridges.insert(agent.clone(), target.clone());
        Some((
            Registration {
                d: d.clone(),
                target,
            },
            rx,
        ))
    }
    /// Writer cutover is ordered against exactly the same lock as the first
    /// nonblocking write. Revocation never disarms an already-forwarded job.
    pub(crate) fn revoke(&self, agent: &AgentId, launch: u32) {
        if let Some(t) = self
            .0
            .lock()
            .unwrap()
            .bridges
            .get_mut(agent)
            .filter(|t| t.launch == launch)
        {
            t.revoked = true;
        }
    }
    pub(crate) fn close(&self) {
        self.0.lock().unwrap().closing = true;
    }
    fn target(&self, agent: &AgentId) -> Option<Target> {
        self.0.lock().unwrap().bridges.get(agent).cloned()
    }
    pub(crate) fn current(&self, t: &Target) -> bool {
        self.0
            .lock()
            .unwrap()
            .bridges
            .get(&t.agent)
            .is_some_and(|v| !v.revoked && v.epoch == t.epoch)
    }
}

fn pending(s: &mut State, d: &Daemon) -> Result<Option<Intent>> {
    if s.intent.is_none() {
        s.intent = Some(d.reg.panel_intent()?);
    }
    let intent = s.intent.clone().flatten();
    if let Some((agent, launch, job)) = &intent {
        let dir = d.cfg.paths.agent_dir(agent);
        // Only the exact existing generation proof, not an idle row, PID or
        // absent socket, resolves uncertainty. No job adoption on restart.
        if writer::proof(&dir, &format!("headless-{launch}"))
            .map_err(|_| "panel writer proof unavailable")?
            .is_some()
        {
            if !d.reg.finish_panel_intent(agent, *launch, job)? {
                return Err("lost panel intent".into());
            }
            s.intent = Some(None);
            return Ok(None);
        }
    }
    Ok(intent)
}
pub(crate) fn fenced(d: &Daemon, agent: &AgentId) -> Result<bool> {
    Ok(pending(&mut d.panels.0.lock().unwrap(), d)?.is_some_and(|p| p.0 == *agent))
}
pub(crate) fn repairable(d: &Daemon, id: &AgentId, launch: u32) -> bool {
    pending(&mut d.panels.0.lock().unwrap(), d)
        .is_ok_and(|intent| intent.is_some_and(|(a, l, _)| a == *id && l == launch))
}
fn begin(d: &Daemon, t: &Target, job: &str) -> Result<()> {
    let mut s = d.panels.0.lock().unwrap();
    if pending(&mut s, d)?.is_some() || !d.reg.begin_panel_intent(&t.agent, t.launch, job)? {
        return Err("panel job already admitted".into());
    }
    s.intent = Some(Some((t.agent.clone(), t.launch, job.to_owned())));
    Ok(())
}
pub(crate) fn settle(d: &Daemon, t: &Target, job: &str) -> Result<()> {
    let mut s = d.panels.0.lock().unwrap();
    if s.bridges.get(&t.agent).is_none_or(|b| b.epoch != t.epoch) {
        return Err("stale panel bridge".into());
    }
    clear(d, t, job, &mut s)
}
fn finish(d: &Daemon, t: &Target, job: &str) -> Result<()> {
    clear(d, t, job, &mut d.panels.0.lock().unwrap())
}
fn clear(d: &Daemon, t: &Target, job: &str, s: &mut State) -> Result<()> {
    if !d.reg.finish_panel_intent(&t.agent, t.launch, job)? {
        return Err("no matching panel intent".into());
    }
    s.intent = Some(None);
    Ok(())
}

pub(crate) fn refused(reason: PanelRefusal) -> PanelReply {
    PanelReply::Refused { reason }
}

/// Admission runs in the target actor, before enqueue, and does not wait for
/// JS or socket I/O on that actor. Once enqueued an Apply is possibly in flight.
pub(crate) fn dispatch(
    d: &Arc<Daemon>,
    target: Target,
    mut q: Query,
    launch: u32,
    live: bool,
    panel_available: bool,
) {
    let fail = |q: Query, r| {
        q.reply.send(refused(r));
    };
    if q.reply.is_closed() && !matches!(q.wire.op, PanelOp::Close { .. }) {
        return;
    }
    if !live || launch != target.launch || !d.panels.current(&target) {
        return fail(q, PanelRefusal::Unavailable);
    }
    let applying = matches!(q.wire.op, PanelOp::Apply { .. });
    if matches!(q.wire.op, PanelOp::Prepare { .. } | PanelOp::Apply { .. }) && !panel_available {
        return fail(q, PanelRefusal::Busy);
    }
    if applying && q.ticket.is_none() {
        return fail(q, PanelRefusal::Invalid);
    }
    if applying
        && q.wire
            .job
            .as_deref()
            .is_none_or(|job| begin(d, &target, job).is_err())
    {
        return fail(q, PanelRefusal::Busy);
    }
    if applying {
        q.fence = Some(WireFence {
            d: d.clone(),
            target: target.clone(),
            job: q.wire.job.clone().expect("checked job"),
            ticket: q.ticket.take().expect("checked ticket"),
            reply: q.reply.clone(),
            written: false,
        });
    }
    if let Err(err) = target.tx.try_send(q) {
        fail(err.into_inner(), PanelRefusal::Unavailable)
    }
}

#[derive(Clone)]
struct Route {
    target: Target,
    remote: String,
}
struct View {
    _slot: tokio::sync::OwnedSemaphorePermit,
    route: Route,
    instance: String,
    snapshot: PanelView,
    plan: Option<(String, PanelPrepared, Instant)>,
    job: Option<PanelJob>,
}
#[derive(Default)]
pub(crate) struct Owner {
    pub life: Life,
    routes: HashMap<String, Route>,
    view: Option<View>,
    touched: Option<Instant>,
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.release();
    }
}

fn wire(t: &Target, op: PanelOp, job: Option<String>) -> BridgePanelCall {
    BridgePanelCall {
        token: ulid(),
        launch: t.launch,
        op,
        job,
    }
}
async fn request(d: &Daemon, t: &Target, op: PanelOp, job: Option<String>) -> PanelReply {
    request_with_ticket(d, t, op, job, None).await
}
async fn request_with_ticket(
    d: &Daemon,
    t: &Target,
    op: PanelOp,
    job: Option<String>,
    ticket: Option<Ticket>,
) -> PanelReply {
    let applying = matches!(op, PanelOp::Apply { .. });
    let Some(h) = d.existing_handle(&t.agent) else {
        return refused(PanelRefusal::Unavailable);
    };
    let (reply, rx) = oneshot::channel();
    if h.tx
        .send(Cmd::Panel {
            target: t.clone(),
            query: Box::new(Query::new(wire(t, op, job), reply, ticket)),
        })
        .is_err()
    {
        return refused(PanelRefusal::Unavailable);
    }
    if let Ok(Ok(reply)) = tokio::time::timeout(TIMEOUT, rx).await
        && d.panels.current(t)
        && d.rpc_live(&t.agent).unwrap_or(false)
        && reply.valid()
    {
        return reply;
    }
    refused(if applying {
        PanelRefusal::Unknown
    } else {
        PanelRefusal::Unavailable
    })
}
impl Owner {
    pub(crate) fn reap_closed(&mut self) {
        if self.view.as_ref().is_some_and(|v| {
            self.life
                .0
                .lock()
                .unwrap()
                .instance
                .as_ref()
                .is_none_or(|(_, i)| *i != v.instance)
        }) {
            self.release();
        }
    }
    fn release(&mut self) {
        if let Some(v) = self.view.take() {
            self.life.close(&v.route.target.agent, &v.instance);
            let (reply, _rx) = oneshot::channel();
            let t = v.route.target;
            let _ = t.tx.try_send(Query::new(
                wire(
                    &t,
                    PanelOp::Close {
                        instance: v.snapshot.instance,
                    },
                    None,
                ),
                reply,
                None,
            ));
        }
    }
    /// Admit the whole verified catalogue or none of it. Truncating a live
    /// offer would leave its spelling looking like an ordinary Pi command.
    fn remember(
        known: &mut BTreeSet<String>,
        offers: &[(String, String)],
    ) -> std::result::Result<(), PanelRefusal> {
        let added = offers
            .iter()
            .filter(|(name, _)| !known.contains(name))
            .count();
        if known.len() + added > MAX_ROUTES {
            return Err(PanelRefusal::Busy);
        }
        known.extend(offers.iter().map(|(name, _)| name.clone()));
        Ok(())
    }
    async fn commands(d: &Daemon, agent: &AgentId) -> Option<Vec<AgentCommand>> {
        let h = d.existing_handle(agent)?;
        let (reply, rx) = oneshot::channel();
        h.tx.send(Cmd::Commands { reply }).ok()?;
        tokio::time::timeout(TIMEOUT, rx).await.ok()?.ok()?.ok()
    }
    async fn catalog(&mut self, d: &Daemon, agent: &AgentId) -> PanelReply {
        self.routes.clear();
        self.release();
        let mut offered = HashMap::new();
        if let Some(target) = d.panels.target(agent)
            && d.rpc_live(agent).unwrap_or(false)
            && let PanelReply::Catalog { routes } =
                request(d, &target, PanelOp::Catalog, None).await
            && !routes.is_empty()
            && let Some(commands) = Self::commands(d, agent).await
            && d.rpc_live(agent).unwrap_or(false)
        {
            let mut state = d.panels.0.lock().unwrap();
            if !state.closing
                && state
                    .bridges
                    .get(agent)
                    .is_some_and(|b| !b.revoked && b.epoch == target.epoch)
            {
                let known = state.discovered.entry(agent.clone()).or_default();
                let verified: Vec<_> = routes
                    .into_iter()
                    .filter(|r| AgentCommand::unique_extension(&commands, &r.invocation))
                    .filter_map(|r| Some((r.invocation, r.route?)))
                    .collect();
                if let Err(reason) = Self::remember(known, &verified) {
                    return refused(reason);
                }
                for (invocation, remote) in verified {
                    let local = ulid();
                    self.routes.insert(
                        local.clone(),
                        Route {
                            target: target.clone(),
                            remote,
                        },
                    );
                    offered.insert(invocation, local);
                }
            }
        }
        let state = d.panels.0.lock().unwrap();
        let routes = state
            .discovered
            .get(agent)
            .into_iter()
            .flatten()
            .map(|name| PanelRoute {
                invocation: name.clone(),
                route: offered.remove(name),
            })
            .collect();
        PanelReply::Catalog { routes }
    }
    pub(crate) async fn call(&mut self, d: &Daemon, c: PanelCall) -> PanelReply {
        use PanelRefusal as R;
        if !matches!(d.reg.is_lightweight_lead(&c.agent_id), Ok(false)) {
            return refused(R::Unavailable);
        }
        if !c.op.valid() {
            return refused(R::Invalid);
        }
        if self.touched.is_some_and(|i| i.elapsed() > SESSION_TTL) {
            self.routes.clear();
            self.release();
        }
        self.touched = Some(Instant::now());
        match c.op {
            PanelOp::Catalog => return self.catalog(d, &c.agent_id).await,
            PanelOp::Open { route } => {
                self.release();
                let Some(r) = self
                    .routes
                    .get(&route)
                    .filter(|r| r.target.agent == c.agent_id)
                    .cloned()
                else {
                    return refused(R::Stale);
                };
                let Ok(slot) = d.panels.1.clone().try_acquire_owned() else {
                    return refused(R::Busy);
                };
                let res = request(
                    d,
                    &r.target,
                    PanelOp::Open {
                        route: r.remote.clone(),
                    },
                    None,
                )
                .await;
                let PanelReply::View { view } = res else {
                    return pass_refusal(res);
                };
                if view.job.is_some() {
                    return refused(R::Invalid);
                }
                let instance = ulid();
                let public = PanelView {
                    instance: instance.clone(),
                    ..view.clone()
                };
                if !self.life.bind(&r.target.agent, &instance) {
                    return refused(R::Stale);
                }
                self.view = Some(View {
                    _slot: slot,
                    instance,
                    route: r,
                    snapshot: view,
                    plan: None,
                    job: None,
                });
                return PanelReply::View { view: public };
            }
            _ => {}
        }
        let Some(v) = &mut self.view else {
            return refused(R::Stale);
        };
        let instance = match &c.op {
            PanelOp::Read { instance }
            | PanelOp::Prepare { instance, .. }
            | PanelOp::Apply { instance, .. }
            | PanelOp::Close { instance }
            | PanelOp::CancelJob { instance, .. } => instance,
            _ => unreachable!(),
        };
        if v.instance != *instance
            || c.agent_id != v.route.target.agent
            || !self
                .life
                .0
                .lock()
                .unwrap()
                .instance
                .as_ref()
                .is_some_and(|(id, i)| id == &c.agent_id && i == instance)
        {
            return refused(R::Stale);
        }
        let t = &v.route.target;
        let i = v.snapshot.instance.clone();
        match c.op {
            PanelOp::Close { .. } => {
                self.release();
                PanelReply::Closed
            }
            PanelOp::Read { .. } => {
                let res = request(
                    d,
                    t,
                    PanelOp::Read {
                        instance: i.clone(),
                    },
                    None,
                )
                .await;
                let PanelReply::View { view } = res else {
                    v.plan = None;
                    return if v
                        .job
                        .as_ref()
                        .is_some_and(|j| !j.phase.terminal() || j.phase == PanelPhase::Unknown)
                    {
                        refused(R::Unknown)
                    } else {
                        pass_refusal(res)
                    };
                };
                if view.instance != i
                    || view.rev < v.snapshot.rev
                    || (view.rev == v.snapshot.rev
                        && (view.rows != v.snapshot.rows
                            || view.actions != v.snapshot.actions
                            || view.title != v.snapshot.title
                            || view.summary != v.snapshot.summary))
                    || view
                        .job
                        .as_ref()
                        .is_some_and(|j| v.job.as_ref().is_none_or(|p| p.job != j.job))
                {
                    v.plan = None;
                    return refused(R::Stale);
                }
                if view.rev != v.snapshot.rev {
                    v.plan = None;
                }
                if let Some(j) = &view.job {
                    v.job = Some(j.clone());
                }
                v.snapshot = view.clone();
                PanelReply::View {
                    view: PanelView {
                        instance: v.instance.clone(),
                        ..view
                    },
                }
            }
            PanelOp::Prepare {
                rev, action_ref, ..
            } => {
                v.plan = None;
                if rev != v.snapshot.rev || !v.snapshot.offers(&action_ref) {
                    return refused(R::Stale);
                }
                let res = request(
                    d,
                    t,
                    PanelOp::Prepare {
                        instance: i.clone(),
                        rev,
                        action_ref,
                    },
                    None,
                )
                .await;
                let PanelReply::Prepared { prepared } = res else {
                    return pass_refusal(res);
                };
                if prepared.instance != i || prepared.rev != rev {
                    return refused(R::Stale);
                }
                let plan = ulid();
                let public = PanelPrepared {
                    instance: v.instance.clone(),
                    plan: plan.clone(),
                    ..prepared.clone()
                };
                v.plan = Some((plan, prepared, Instant::now()));
                PanelReply::Prepared { prepared: public }
            }
            PanelOp::Apply { plan, .. } => {
                let Some((key, p, born)) = v.plan.take() else {
                    return refused(R::Stale);
                };
                if key != plan || born.elapsed() > PLAN_TTL || p.rev != v.snapshot.rev {
                    return refused(R::Stale);
                }
                let job = ulid();
                let res = request_with_ticket(
                    d,
                    t,
                    PanelOp::Apply {
                        instance: i,
                        plan: p.plan,
                    },
                    Some(job.clone()),
                    Some(Ticket {
                        life: self.life.clone(),
                        binding: (t.agent.clone(), v.instance.clone()),
                    }),
                )
                .await;
                match res {
                    PanelReply::Job { job: j } if j.job == job => {
                        v.job = Some(j.clone());
                        PanelReply::Job { job: j }
                    }
                    PanelReply::Refused { .. } => res,
                    _ => refused(R::Unknown),
                }
            }
            PanelOp::CancelJob { job, .. } => {
                if !v
                    .job
                    .as_ref()
                    .is_some_and(|j| j.job == job && j.can_cancel && !j.phase.terminal())
                {
                    return refused(R::Stale);
                }
                let res = request(
                    d,
                    t,
                    PanelOp::CancelJob {
                        instance: i,
                        job: job.clone(),
                    },
                    None,
                )
                .await;
                match res {
                    PanelReply::Job { job: j } if j.job == job => {
                        v.job = Some(j.clone());
                        PanelReply::Job { job: j }
                    }
                    other => pass_refusal(other),
                }
            }
            _ => unreachable!(),
        }
    }
}
fn pass_refusal(res: PanelReply) -> PanelReply {
    if matches!(res, PanelReply::Refused { .. }) {
        res
    } else {
        refused(PanelRefusal::Invalid)
    }
}
