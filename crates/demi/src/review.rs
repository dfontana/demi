//! Owner-facing feature review CLI. All persisted state goes through the typed
//! daemon client; Hunk output is a manually-run plan, never an invocation.

use std::path::PathBuf;

use demi_daemon::util::Result;
use demi_protocol::ids::FeatureId;
use demi_protocol::review::{
    ReviewBindParams, ReviewCreateParams, ReviewGetParams, ReviewPublishParams, ReviewRecordParams,
};
use serde::Serialize;
use serde_json::json;

use crate::{Client, Review, ReviewAction, ReviewRecordAction};

pub(super) fn command(client: &mut Client, review: Review) -> Result<()> {
    match review.action {
        ReviewAction::List => {
            let rows = client.review_list()?;
            print_json(&rows)
        }
        ReviewAction::Create { repo_dir, title } => {
            let repo_dir = match repo_dir {
                Some(path) => std::fs::canonicalize(&path)
                    .map_err(|error| format!("{}: {error}", path.display()))?,
                None => std::env::current_dir().map_err(|error| error.to_string())?,
            };
            let created = client
                .review_create(ReviewCreateParams {
                    repo_dir: repo_dir
                        .into_os_string()
                        .into_string()
                        .map_err(|_| "review workspace path must be valid UTF-8".to_owned())?,
                    title: title.join(" "),
                })
                .map_err(|err| write_error(err, "demi review list"))?;
            print_json(&created)
        }
        ReviewAction::Publish {
            feature,
            base,
            tip,
            summary,
        } => {
            let inspect = format!("demi review get {feature}");
            let feature_id = FeatureId(feature);
            let detail = client.review_get(ReviewGetParams {
                feature_id: feature_id.clone(),
                round: None,
            })?;
            let expected_round = detail
                .feature
                .current_round
                .as_ref()
                .map(|round| round.round);
            let published = client
                .review_publish(ReviewPublishParams {
                    feature_id,
                    expected_round,
                    base,
                    tip,
                    summary,
                })
                .map_err(|err| write_error(err, &inspect))?;
            print_json(&published)
        }
        ReviewAction::Get { feature, round } => {
            let detail = client.review_get(ReviewGetParams {
                feature_id: FeatureId(feature),
                round,
            })?;
            print_json(&detail)
        }
        ReviewAction::Bind {
            feature,
            session_id,
            detach,
        } => {
            let inspect = format!("demi review get {feature}");
            let result = client
                .review_bind(ReviewBindParams {
                    feature_id: FeatureId(feature),
                    session_id: if detach { None } else { session_id },
                })
                .map_err(|err| write_error(err, &inspect))?;
            print_json(&result)
        }
        ReviewAction::Record { action } => record(client, action),
        ReviewAction::Hunk { feature, round } => hunk(client, feature, round),
    }
}

fn record(client: &mut Client, action: ReviewRecordAction) -> Result<()> {
    let (feature, entry) = match action {
        ReviewRecordAction::Decision { feature, text } => (
            feature,
            json!({"kind":"decision_open", "text":text.join(" ")}),
        ),
        ReviewRecordAction::ResolveDecision {
            feature,
            item,
            text,
        } => (
            feature,
            json!({"kind":"decision_resolve", "itemId":item, "text":text.join(" ")}),
        ),
        ReviewRecordAction::Blocker { feature, text } => (
            feature,
            json!({"kind":"blocker_open", "text":text.join(" ")}),
        ),
        ReviewRecordAction::ResolveBlocker {
            feature,
            item,
            text,
        } => (
            feature,
            json!({"kind":"blocker_resolve", "itemId":item, "text":text.join(" ")}),
        ),
        ReviewRecordAction::Evidence {
            feature,
            round,
            tip,
            label,
            outcome,
            detail,
        } => (
            feature,
            json!({"kind":"evidence", "round":round, "tip":tip, "label":label, "outcome":outcome, "detail":detail}),
        ),
        ReviewRecordAction::Approval {
            feature,
            round,
            tip,
            outcome,
            text,
        } => (
            feature,
            json!({"kind":"approval", "round":round, "tip":tip, "outcome":outcome, "text":text}),
        ),
    };
    let entry =
        serde_json::from_value(entry).map_err(|error| format!("invalid review record: {error}"))?;
    let inspect = format!("demi review get {feature}");
    let detail = client
        .review_record(ReviewRecordParams {
            feature_id: FeatureId(feature),
            entry,
        })
        .map_err(|err| write_error(err, &inspect))?;
    print_json(&detail)
}

fn hunk(client: &mut Client, feature: String, round: Option<u32>) -> Result<()> {
    let detail = client.review_get(ReviewGetParams {
        feature_id: FeatureId(feature),
        round,
    })?;
    let Some(round) = detail.selected_round else {
        return Err("feature review has no published round".into());
    };
    // Prefer the registered managed lead workspace for a handoff; otherwise
    // use the immutable owner-selected external review workspace.
    let repo = PathBuf::from(
        detail
            .feature
            .managed
            .as_ref()
            .map_or(detail.feature.workspace_root.as_str(), |managed| {
                managed.workspace_root.as_str()
            }),
    );
    let commands = super::review_hunk::commands(
        &repo,
        round.base.as_str(),
        round.tip.as_str(),
        detail.feature.hunk_session_id.as_deref(),
    )?;
    outln!(
        "Pinned review round {} ({} → {}):",
        round.round,
        round.base,
        round.tip
    );
    if let Some(managed) = &detail.feature.managed {
        outln!(
            "Managed lead {} ({}) · workspace {} ({}) · pinned base {}",
            managed.lead_name,
            managed.lead_id,
            managed.workspace_name,
            managed.workspace_id,
            managed.pinned_base
        );
        if let Some(evidence) = &round.managed_evidence {
            outln!(
                "Handoff verified at {} · {} descendant agents · {} descendant workspaces",
                evidence.verified_at.0,
                evidence.descendant_agents,
                evidence.descendant_workspaces
            );
        }
    } else {
        outln!("Standalone owner-pinned review; no managed lineage proof.");
    }
    outln!("Open in Hunk (run manually):\n  {}", commands.open);
    if let Some(bound) = commands.bound {
        outln!(
            "Saved window ID is advisory. Inspect the window before reloading:\n  {}",
            bound.inspect
        );
        outln!(
            "If it is the intended window, reload it manually:\n  {}",
            bound.reload
        );
        outln!("Verify Hunk shows the expected repository and pinned pair before reviewing.");
    }
    Ok(())
}

fn write_error(err: crate::client::CallError, inspect: &str) -> String {
    if err.code().is_none() {
        format!("{err}; outcome may be unknown. Check with `{inspect}` before retrying.")
    } else {
        err.into()
    }
}

fn print_json(value: &impl Serialize) -> Result<()> {
    outln!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|error| error.to_string())?
    );
    Ok(())
}
