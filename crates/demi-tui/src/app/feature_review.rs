//! Feature-review navigation and presentation. Persistence and all review
//! effects stay behind the host contract; this module never calls Hunk.
use demi_protocol::review::{Approval, Evidence, ReviewDetail, ReviewSummary};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};

use demi_render::theme;

#[derive(Clone, Debug, Default)]
pub(super) struct FeatureReviewState {
    pub summaries: Vec<ReviewSummary>,
    pub selected: usize,
    pub detail: Option<ReviewDetail>,
    pub refreshing: bool,
    pub loading_detail: bool,
    pub error: Option<String>,
    pub generation: u64,
    pub detail_scroll: u16,
}

impl FeatureReviewState {
    pub fn selected(&self) -> Option<&ReviewSummary> {
        self.summaries.get(self.selected)
    }

    pub fn replace(&mut self, summaries: Vec<ReviewSummary>) {
        let selected_id = self.selected().map(|summary| summary.feature_id.clone());
        self.summaries = summaries;
        self.selected = selected_id
            .and_then(|id| {
                self.summaries
                    .iter()
                    .position(|summary| summary.feature_id == id)
            })
            .unwrap_or(0)
            .min(self.summaries.len().saturating_sub(1));
        self.detail = None;
        self.refreshing = false;
        self.error = None;
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.summaries.is_empty() {
            self.selected = 0;
            return;
        }
        let next = self
            .selected
            .saturating_add_signed(delta)
            .min(self.summaries.len() - 1);
        if next != self.selected {
            self.selected = next;
            if self.loading_detail {
                self.invalidate_request();
            }
            self.detail = None;
        }
    }

    pub fn invalidate_request(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.refreshing = false;
        self.loading_detail = false;
        self.error = None;
    }
}

pub(super) fn draw_feature_review(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    state: &FeatureReviewState,
) {
    if let Some(detail) = &state.detail {
        draw_detail(frame, area, detail, state);
    } else {
        draw_list(frame, area, state);
    }
}

fn draw_list(frame: &mut ratatui::Frame<'_>, area: Rect, state: &FeatureReviewState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Feature review", theme::ACCENT),
            Span::styled("  Enter detail · r refresh · Esc return", theme::MUTED),
        ])),
        chunks[0],
    );
    let entries = state
        .summaries
        .iter()
        .map(|summary| {
            let round = summary.current_round.as_ref();
            let round_label = round.map_or_else(
                || "no published round".to_owned(),
                |r| {
                    let tip: String = r.tip.chars().take(8).collect();
                    format!("round {} @ {} · {} files", r.round, tip, r.files_changed)
                },
            );
            let evidence = &summary.current_evidence;
            let approval = summary.current_approval.as_ref().filter(|a| approval_is_current(a, round));
            let approval_label = if state.refreshing || state.error.is_some() {
                "approval status unverified"
            } else {
                approval.map_or("not approved", |a| match a.outcome {
                    demi_protocol::review::ApprovalOutcome::Approve => "approved",
                    demi_protocol::review::ApprovalOutcome::Withdraw => "approval withdrawn",
                })
            };
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(summary.title.clone(), theme::HIGHLIGHT),
                    Span::styled(format!("  {round_label}"), theme::MUTED),
                ]),
                Line::from(format!(
                    "  {} decision(s) · {} blocker(s) · evidence pass/fail/gap {}/{}/{} · {approval_label}",
                    summary.pending_decisions, summary.open_blockers, evidence.pass, evidence.fail, evidence.gap
                )),
                Line::from(summary.managed.as_ref().map_or_else(
                    || "  Standalone owner review · manual pin, no managed lineage verification".to_owned(),
                    |managed| format!("  Managed lead {} · workspace {}", managed.lead_name, managed.workspace_name),
                )),
                Line::from(format!("  {}", round.map_or("Create/publish a round with the CLI".to_owned(), |r| r.summary.clone()))),
            ])
        })
        .collect::<Vec<_>>();
    let mut selected = ListState::default();
    selected.select((!entries.is_empty()).then_some(state.selected));
    let title = if state.refreshing {
        "Refreshing…"
    } else if state.error.is_some() {
        "Cached feature data · refresh failed"
    } else {
        "Features · sorted by latest update"
    };
    let block = Block::default().borders(Borders::ALL).title(title);
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new(if state.refreshing {
                "Loading feature reviews…"
            } else {
                "No feature reviews. Create one with `demi review create --repo-dir <path> <title>`."
            })
            .block(block)
            .wrap(Wrap { trim: true }),
            chunks[1],
        );
    } else {
        frame.render_stateful_widget(
            List::new(entries)
                .block(block)
                .highlight_style(theme::HIGHLIGHT),
            chunks[1],
            &mut selected,
        );
    }
    if let Some(error) = &state.error {
        frame.render_widget(
            Paragraph::new(format!("Review refresh failed: {error}")),
            chunks[0],
        );
    }
}

fn draw_detail(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    detail: &ReviewDetail,
    state: &FeatureReviewState,
) {
    let round = detail.selected_round.as_ref();
    let data_fresh = !state.refreshing && state.error.is_none();
    let round_label = round.map_or("No published rounds".to_owned(), |r| {
        format!(
            "Round {} · {} files changed · {}",
            r.round, r.files_changed, r.tip
        )
    });
    let counts = &detail.feature.current_evidence;
    let approval = detail
        .approval
        .as_ref()
        .filter(|a| approval_is_current(a, round));
    let approval_label = if !data_fresh {
        "approval not verified current"
    } else {
        approval.map_or("not approved", |a| match a.outcome {
            demi_protocol::review::ApprovalOutcome::Approve => "approved",
            demi_protocol::review::ApprovalOutcome::Withdraw => "approval withdrawn",
        })
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(detail.feature.title.clone(), theme::ACCENT),
            Span::styled(format!("  · {round_label}"), theme::MUTED),
        ]),
        Line::from(format!(
            "{} pending decisions · {} open blockers",
            detail.feature.pending_decisions, detail.feature.open_blockers
        )),
        Line::from(format!(
            "Evidence pass/fail/gap {}/{}/{} · {approval_label}",
            counts.pass, counts.fail, counts.gap
        )),
        Line::from(round.map_or_else(
            || "No current round. Use the CLI to publish one.".to_owned(),
            |r| r.summary.clone(),
        )),
        Line::from(round.map_or_else(String::new, |r| format!("Base {}", r.base))),
        Line::from(match &detail.feature.managed {
            Some(managed) => format!(
                "MANAGED · lead {} ({}) · workspace {} ({})",
                managed.lead_name, managed.lead_id, managed.workspace_name, managed.workspace_id
            ),
            None => "STANDALONE OWNER REVIEW · manual pair; no managed lineage verification".into(),
        }),
        Line::from(match &detail.feature.managed {
            Some(managed) => format!(
                "Workspace path: {} · pinned base {}",
                managed.workspace_root, managed.pinned_base
            ),
            None => format!("Review workspace: {}", detail.feature.workspace_root),
        }),
        Line::from(round.and_then(|r| r.managed_evidence.as_ref()).map_or_else(
            || "No registry-validated managed handoff evidence for this round".to_owned(),
            |evidence| {
                format!(
                    "Handoff verified at {} · descendants: {} agent(s), {} workspace(s)",
                    evidence.verified_at.0,
                    evidence.descendant_agents,
                    evidence.descendant_workspaces
                )
            },
        )),
        Line::from(if detail.feature.hunk_session_id.is_some() {
            "Hunk: saved window ID (unverified)"
        } else {
            "Hunk: no saved window ID"
        }),
        Line::from(""),
        Line::from(Span::styled("DECISIONS", theme::HIGHLIGHT)),
    ];
    if detail.decisions.is_empty() {
        lines.push(Line::from("None recorded"));
    } else {
        for item in &detail.decisions {
            let status = item.resolution.as_ref().map_or("OPEN", |_| "RESOLVED");
            lines.push(Line::from(format!("[{status}] {}", item.text)));
            if let Some(resolution) = &item.resolution {
                lines.push(Line::from(format!("  Resolution: {}", resolution.text)));
            }
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("BLOCKERS", theme::HIGHLIGHT)));
    if detail.blockers.is_empty() {
        lines.push(Line::from("None recorded"));
    } else {
        for item in &detail.blockers {
            let status = item.resolution.as_ref().map_or("OPEN", |_| "RESOLVED");
            lines.push(Line::from(format!("[{status}] {}", item.text)));
            if let Some(resolution) = &item.resolution {
                lines.push(Line::from(format!("  Resolution: {}", resolution.text)));
            }
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("EVIDENCE", theme::HIGHLIGHT)));
    if detail.evidence.is_empty() {
        lines.push(Line::from("None recorded for this round"));
    } else {
        for evidence in &detail.evidence {
            let current = data_fresh && evidence_is_current(evidence, round);
            let label = if current {
                "CURRENT"
            } else {
                "STALE — not current"
            };
            let outcome = format!("{:?}", evidence.outcome).to_ascii_lowercase();
            lines.push(Line::from(vec![
                Span::styled(
                    format!("[{label}] "),
                    if current { theme::OK } else { theme::MUTED },
                ),
                Span::raw(format!(
                    "{} · {outcome} · round {} · tip {}",
                    evidence.label, evidence.round, evidence.tip
                )),
            ]));
            if !evidence.detail.is_empty() {
                lines.push(Line::from(format!("  {}", evidence.detail)));
            }
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("APPROVAL", theme::HIGHLIGHT)));
    match detail
        .approval
        .as_ref()
        .filter(|approval| data_fresh && approval_is_current(approval, round))
    {
        Some(approval) => {
            let outcome = match approval.outcome {
                demi_protocol::review::ApprovalOutcome::Approve => "APPROVED",
                demi_protocol::review::ApprovalOutcome::Withdraw => "WITHDRAWN",
            };
            lines.push(Line::from(format!("{outcome} · {}", approval.text)));
        }
        None if !data_fresh => {
            lines.push(Line::from("Approval not verified current; cached detail"));
        }
        None => lines.push(Line::from("No current approval for this round and tip")),
    }
    lines.push(Line::from(""));
    let history_command = detail.rounds.first().map_or_else(
        || format!("demi review get {}", detail.feature.feature_id),
        |round| {
            format!(
                "demi review get {} --round {}",
                detail.feature.feature_id, round.round
            )
        },
    );
    lines.push(Line::from(format!(
        "{} round(s) · inspect a pinned round: `{history_command}`",
        detail.rounds.len()
    )));
    if let Some(error) = &state.error {
        lines.push(Line::from(format!(
            "Refresh failed; cached content is not current: {error}"
        )));
    }
    let title = if state.refreshing {
        "Feature review · refreshing…"
    } else if state.error.is_some() {
        "Cached detail · refresh failed"
    } else {
        "Feature review detail · Esc returns to list"
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(title))
            .wrap(Wrap { trim: true })
            .scroll((state.detail_scroll, 0)),
        area,
    );
}

fn evidence_is_current(
    evidence: &Evidence,
    round: Option<&demi_protocol::review::ReviewRound>,
) -> bool {
    round.is_some_and(|round| evidence.round == round.round && evidence.tip == round.tip)
}

fn approval_is_current(
    approval: &Approval,
    round: Option<&demi_protocol::review::ReviewRound>,
) -> bool {
    round.is_some_and(|round| approval.round == round.round && approval.tip == round.tip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use demi_protocol::ids::{FeatureId, ReviewItemId, Timestamp};
    use demi_protocol::review::{ApprovalOutcome, EvidenceCounts, EvidenceOutcome, ReviewRound};

    fn summary(id: &str) -> ReviewSummary {
        ReviewSummary {
            feature_id: FeatureId::from(id),
            title: id.into(),
            workspace_root: "/tmp/repo".into(),
            updated_at: Timestamp(0),
            current_round: None,
            pending_decisions: 0,
            open_blockers: 0,
            current_evidence: EvidenceCounts::default(),
            current_approval: None,
            hunk_session_id: None,
            managed: None,
        }
    }

    fn round() -> ReviewRound {
        ReviewRound {
            round: 3,
            base: "a".repeat(40),
            tip: "b".repeat(40),
            summary: "change".into(),
            published_at: Timestamp(0),
            files_changed: 1,
            managed_evidence: None,
        }
    }

    #[test]
    fn refresh_preserves_selection_by_feature_identity() {
        let mut state = FeatureReviewState {
            summaries: vec![summary("feature-a"), summary("feature-b")],
            selected: 1,
            refreshing: true,
            ..FeatureReviewState::default()
        };
        state.replace(vec![summary("feature-b"), summary("feature-a")]);
        assert_eq!(
            state.selected().unwrap().feature_id,
            FeatureId::from("feature-b")
        );
        assert!(!state.refreshing);
    }

    #[test]
    fn switching_features_invalidates_inflight_detail_but_not_inflight_list() {
        let mut state = FeatureReviewState {
            summaries: vec![summary("feature-a"), summary("feature-b")],
            refreshing: true,
            loading_detail: true,
            generation: 7,
            ..FeatureReviewState::default()
        };
        state.move_selection(1);
        assert_eq!(state.generation, 8);
        assert!(!state.refreshing);
        state.refreshing = true;
        state.move_selection(-1);
        assert_eq!(state.generation, 8);
        assert!(state.refreshing);
    }

    #[test]
    fn stale_round_evidence_and_approval_are_never_current() {
        let round = round();
        let evidence = Evidence {
            item_id: ReviewItemId::from("evidence"),
            round: round.round,
            tip: round.tip.clone(),
            label: "tests".into(),
            outcome: EvidenceOutcome::Pass,
            detail: "passed".into(),
            at: Timestamp(0),
        };
        assert!(evidence_is_current(&evidence, Some(&round)));
        let mut stale = evidence.clone();
        stale.round -= 1;
        assert!(!evidence_is_current(&stale, Some(&round)));
        stale.round = round.round;
        stale.tip = "c".repeat(40);
        assert!(!evidence_is_current(&stale, Some(&round)));

        let approval = Approval {
            round: round.round,
            tip: round.tip.clone(),
            outcome: ApprovalOutcome::Approve,
            text: "approved".into(),
            at: Timestamp(0),
        };
        assert!(approval_is_current(&approval, Some(&round)));
        let mut stale_approval = approval;
        stale_approval.tip = "c".repeat(40);
        assert!(!approval_is_current(&stale_approval, Some(&round)));
    }
}
