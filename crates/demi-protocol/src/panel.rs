//! Private, opt-in management projections. No panel record is a prompt, tool,
//! transcript event or authority to invoke an arbitrary harness command.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::AgentId;

pub const CAPABILITY: &str = "panel.v1";
pub const MAX_BYTES: usize = 64 * 1024;
pub const MAX_ROUTES: usize = 16;
pub const MAX_ROWS: usize = 100;
pub const MAX_ACTIONS: usize = 16;
pub const MAX_DETAILS: usize = 16;
pub const MAX_LABEL: usize = 256;
pub const MAX_DETAIL: usize = 2048;

/// Handles contain neither a filesystem path nor a command payload.
pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// One line of inert text. Reject unsafe controls rather than normalizing a
/// reviewed subject into a different visible subject.
pub fn plain(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(|c| c.is_control() || matches!(c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
}

macro_rules! record {
    ($(#[$attr:meta])* $name:ident {$($(#[$fieldattr:meta])* $field:ident : $ty:ty),* $(,)?}) => {
        $(#[$attr])* #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all="camelCase", deny_unknown_fields)]
        pub struct $name { $($(#[$fieldattr])* pub $field: $ty,)* }
    };
}
macro_rules! vocabulary {
    ($name:ident {$($value:ident),* $(,)?}) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all="camelCase")]
        pub enum $name { $($value,)* }
    };
}
vocabulary!(PanelPhase {
    Pending,
    Working,
    WaitingForBrowser,
    Succeeded,
    NoChange,
    Partial,
    Failed,
    Unknown,
    Cancelled
});
vocabulary!(PanelRefusal {
    Unavailable,
    Stale,
    Invalid,
    Busy,
    Unsupported,
    Unknown
});

impl PanelPhase {
    pub fn terminal(self) -> bool {
        !matches!(
            self,
            Self::Pending | Self::Working | Self::WaitingForBrowser
        )
    }
}

record!(PanelRoute {
    invocation: String,
    /// None if a previously discovered target route is no longer live.
    route: Option<String>,
});
record!(PanelDetail {
    label: String,
    value: String
});
record!(PanelAction { action_ref: String, label: String, disabled_reason: Option<String>,
    /// One explicitly opted-in primary row toggle, invoked with Space.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    direct: bool,
    /// Optional uppercase shortcut for this row or the entire panel. Panel-wide keys cannot shadow any row key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    key: Option<String>,
});
record!(PanelRow {
    id: String, group: Option<String>, label: String, state: Option<String>,
    details: Vec<PanelDetail>, actions: Vec<PanelAction>,
});
record!(PanelJob {
    job: String,
    phase: PanelPhase,
    can_cancel: bool
});
record!(PanelView {
    instance: String, rev: u32, title: String, summary: Option<String>,
    rows: Vec<PanelRow>, actions: Vec<PanelAction>, job: Option<PanelJob>,
});
record!(PanelReview {
    change: String,
    location: String
});
record!(PanelPrepared {
    instance: String,
    rev: u32,
    plan: String,
    review: PanelReview
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PanelOp {
    Catalog,
    Open {
        route: String,
    },
    Read {
        instance: String,
    },
    Prepare {
        instance: String,
        rev: u32,
        action_ref: String,
    },
    Apply {
        instance: String,
        plan: String,
    },
    CancelJob {
        instance: String,
        job: String,
    },
    Close {
        instance: String,
    },
}
record!(PanelCall {
    agent_id: AgentId,
    op: PanelOp
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum PanelReply {
    Catalog { routes: Vec<PanelRoute> },
    View { view: PanelView },
    Prepared { prepared: PanelPrepared },
    Job { job: PanelJob },
    Closed,
    Refused { reason: PanelRefusal },
}

// Private, directed notification. Discovery takes no configuration or inputs.
record!(BridgePanelCall {
    token: String, launch: u32, op: PanelOp,
    /// Supplied only with Apply: independent of the lifetime of the view.
    job: Option<String>,
});
record!(BridgePanelReply {
    token: String,
    reply: PanelReply
});
// Sent on the original bridge connection only, never queued on reconnect.
record!(BridgePanelSettle {
    job: String,
    phase: PanelPhase
});

impl PanelReview {
    pub fn valid(&self) -> bool {
        plain(&self.change, MAX_DETAIL) && plain(&self.location, MAX_DETAIL)
    }
}
impl PanelJob {
    pub fn valid(&self) -> bool {
        valid_id(&self.job) && !(self.can_cancel && self.phase.terminal())
    }
}
fn add_keys<'a>(keys: &mut HashSet<&'a str>, actions: &'a [PanelAction]) -> bool {
    actions
        .iter()
        .filter_map(|a| a.key.as_deref())
        .all(|k| k.len() == 1 && k.as_bytes()[0].is_ascii_uppercase() && keys.insert(k))
}
impl PanelView {
    pub fn valid(&self) -> bool {
        let mut panel_keys = HashSet::new();
        let mut row_ids = HashSet::new();
        let mut actions = HashSet::new();
        let mut check_actions = |a: &[PanelAction]| {
            a.len() <= MAX_ACTIONS
                && a.iter().all(|a| {
                    valid_id(&a.action_ref)
                        && actions.insert(a.action_ref.clone())
                        && plain(&a.label, MAX_LABEL)
                        && a.disabled_reason
                            .as_ref()
                            .is_none_or(|s| plain(s, MAX_LABEL))
                })
        };
        valid_id(&self.instance)
            && plain(&self.title, MAX_LABEL)
            && self.summary.as_ref().is_none_or(|s| plain(s, MAX_DETAIL))
            && self.job.as_ref().is_none_or(PanelJob::valid)
            && self.actions.iter().all(|a| !a.direct)
            && add_keys(&mut panel_keys, &self.actions)
            && check_actions(&self.actions)
            && self.rows.len() <= MAX_ROWS
            && self.rows.iter().all(|r| {
                let mut keys = panel_keys.clone();
                valid_id(&r.id)
                    && row_ids.insert(&r.id)
                    && plain(&r.label, MAX_LABEL)
                    && r.state.as_ref().is_none_or(|s| plain(s, MAX_LABEL))
                    && r.group.as_ref().is_none_or(|s| plain(s, MAX_LABEL))
                    && r.details.len() <= MAX_DETAILS
                    && r.details
                        .iter()
                        .all(|d| plain(&d.label, MAX_LABEL) && plain(&d.value, MAX_DETAIL))
                    && r.actions.iter().filter(|a| a.direct).count() <= 1
                    && add_keys(&mut keys, &r.actions)
                    && check_actions(&r.actions)
            })
    }
    pub fn offers(&self, action_ref: &str) -> bool {
        self.actions
            .iter()
            .chain(self.rows.iter().flat_map(|r| &r.actions))
            .any(|a| a.action_ref == action_ref && a.disabled_reason.is_none())
    }
}
impl PanelOp {
    pub fn valid(&self) -> bool {
        match self {
            Self::Catalog => true,
            Self::Open { route } => valid_id(route),
            Self::Read { instance } | Self::Close { instance } => valid_id(instance),
            Self::Prepare {
                instance,
                action_ref,
                ..
            } => valid_id(instance) && valid_id(action_ref),
            Self::Apply { instance, plan } => valid_id(instance) && valid_id(plan),
            Self::CancelJob { instance, job } => valid_id(instance) && valid_id(job),
        }
    }
}
impl PanelReply {
    pub fn valid(&self) -> bool {
        if !serde_json::to_vec(self).is_ok_and(|v| v.len() <= MAX_BYTES) {
            return false;
        }
        match self {
            Self::Catalog { routes } => {
                let mut invocations = HashSet::new();
                let mut handles = HashSet::new();
                routes.len() <= MAX_ROUTES
                    && routes.iter().all(|r| {
                        valid_id(&r.invocation)
                            && invocations.insert(&r.invocation)
                            && r.route
                                .as_ref()
                                .is_none_or(|s| valid_id(s) && handles.insert(s))
                    })
            }
            Self::Prepared { prepared: p } => {
                valid_id(&p.instance) && valid_id(&p.plan) && p.review.valid()
            }
            Self::Job { job } => job.valid(),
            Self::View { view } => view.valid(),
            Self::Closed | Self::Refused { .. } => true,
        }
    }
}
