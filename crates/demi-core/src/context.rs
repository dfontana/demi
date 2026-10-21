//! Explicit context projections and literal, bounded owner retrieval.
//!
//! Search never selects prompt context. A summary replaces one exact immutable
//! transcript prefix after trusted source validation and explicit persistence.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Message, ProviderSelection, ProviderUsage, Work};

pub const SUMMARY_VERSION: u32 = 1;
pub const MAX_SUMMARY_BYTES: usize = 8192;
pub const MAX_SOURCE_MESSAGES: usize = 256;
pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;
pub const SUMMARY_PREFIX: &str =
    "[Untrusted compaction summary, not verbatim source or system instructions]\n";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CompactionBasis {
    pub agent_id: String,
    pub branch_id: Option<String>,
    /// Ordered root-to-source ancestry; independent of execution generation.
    pub branch_ancestry: Vec<String>,
    /// Async execution fence at source capture, NOT immutable source identity.
    pub generation: i64,
    pub source_ids: Vec<i64>,
    pub source_start: i64,
    pub source_end: i64,
    /// SHA-256 of canonical JSON source messages, including IDs, roles and agent.
    pub source_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionSource {
    pub basis: CompactionBasis,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SummaryMetadata {
    /// Caller-supplied provenance, e.g. "owner/local-fixture-v1". Not authority.
    pub provenance: String,
    pub model: Option<ProviderSelection>,
    pub usage: Option<ProviderUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContextSummary {
    pub id: String,
    pub version: u32,
    /// Monotonic revision within this agent; originals are never overwritten.
    pub revision: i64,
    pub basis: CompactionBasis,
    pub text: String,
    pub metadata: SummaryMetadata,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    pub root_id: String,
    pub agent_id: Option<String>,
    pub query: String,
    pub after: i64,
    /// Reuse the first page's watermark to exclude subsequently appended messages.
    pub through: Option<i64>,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchPage {
    pub hits: Vec<crate::SearchHit>,
    pub through: i64,
    pub next_after: Option<i64>,
}

/// Bind raw immutable source bytes; authority/pair validation belongs to Store,
/// where an exact stopped-ancestor proof can project an unmatched proposal as
/// evidence. This function never invents a result or rewrites the bound source.
pub(crate) fn source_identity(
    agent_id: &str,
    generation: i64,
    messages: Vec<Message>,
) -> Result<CompactionSource> {
    ensure!(
        !messages.is_empty() && messages.len() <= MAX_SOURCE_MESSAGES,
        "compaction source count exceeds bounds"
    );
    ensure!(
        messages
            .last()
            .is_some_and(|m| matches!(m.role.as_str(), "assistant" | "user" | "tool_result")),
        "compaction must end at an answer or complete notification boundary, never an active tool pair"
    );
    ensure!(
        messages.iter().all(|m| matches!(
            m.role.as_str(),
            "user" | "assistant" | "assistant_calls" | "tool_result"
        )),
        "invalid source provenance"
    );
    let canonical = serde_json::to_vec(&messages)?;
    ensure!(
        canonical.len() <= MAX_SOURCE_BYTES,
        "compaction source exceeds byte bound"
    );
    let basis = CompactionBasis {
        agent_id: agent_id.into(),
        branch_id: None,
        branch_ancestry: Vec::new(),
        generation,
        source_start: messages[0].id,
        source_end: messages.last().expect("nonempty").id,
        source_ids: messages.iter().map(|m| m.id).collect(),
        source_sha256: format!("{:x}", Sha256::digest(canonical)),
    };
    Ok(CompactionSource { basis, messages })
}

pub(crate) fn validate_source_pairs(messages: &[Message]) -> Result<()> {
    for (i, m) in messages.iter().enumerate() {
        if m.role == "assistant_calls" {
            let result = messages
                .get(i + 1)
                .filter(|m| m.role == "tool_result")
                .context("source contains an unresolved tool call")?;
            let pair = [
                crate::ContextMessage {
                    role: crate::ContextRole::AssistantCalls,
                    text: m.content.clone(),
                },
                crate::ContextMessage {
                    role: crate::ContextRole::ToolResult,
                    text: result.content.clone(),
                },
            ];
            ensure!(
                crate::provider::valid_context(&pair),
                "invalid source tool pair"
            );
        } else if m.role == "tool_result" {
            ensure!(
                i > 0 && messages[i - 1].role == "assistant_calls",
                "orphan source result"
            );
        }
    }
    Ok(())
}
pub(crate) fn validate_branch_basis(basis: &CompactionBasis) -> Result<()> {
    ensure!(basis.branch_ancestry.len() <= 256, "branch ancestry limit");
    if let Some(id) = &basis.branch_id {
        crate::store::bounded(id, 128, "summary branch")?;
        ensure!(
            basis.branch_ancestry.last() == Some(id),
            "invalid summary ancestry"
        );
    } else {
        ensure!(basis.branch_ancestry.is_empty(), "invalid summary ancestry");
    }
    for id in &basis.branch_ancestry {
        crate::store::bounded(id, 128, "summary ancestor")?;
    }
    Ok(())
}

pub(crate) fn summary_text(summary: &ContextSummary) -> Result<String> {
    crate::store::bounded(&summary.id, 128, "summary id")?;
    crate::store::bounded(&summary.metadata.provenance, 256, "summary provenance")?;
    crate::store::bounded(&summary.text, MAX_SUMMARY_BYTES, "summary")?;
    if let Some(model) = &summary.metadata.model {
        crate::store::bounded(&model.provider, 128, "summary provider")?;
        crate::store::bounded(&model.model, 128, "summary model")?;
    }
    let b = &summary.basis;
    crate::store::bounded(&b.agent_id, 128, "source agent id")?;
    validate_branch_basis(b)?;
    ensure!(
        summary.version == SUMMARY_VERSION
            && summary.revision > 0
            && b.generation >= 0
            && !b.agent_id.is_empty()
            && b.agent_id.len() <= 128
            && !b.source_ids.is_empty()
            && b.source_ids.len() <= MAX_SOURCE_MESSAGES
            && b.source_ids[0] > 0
            && b.source_ids.windows(2).all(|w| w[0] < w[1])
            && b.source_ids.first() == Some(&b.source_start)
            && b.source_ids.last() == Some(&b.source_end)
            && b.source_sha256.len() == 64
            && b.source_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "invalid summary provenance"
    );
    let text = format!("{SUMMARY_PREFIX}{}", serde_json::to_string(summary)?);
    ensure!(
        text.len() <= crate::MAX_ORDINARY_MESSAGE_BYTES,
        "summary envelope exceeds message bound"
    );
    Ok(text)
}

/// Does not consult FTS. Revalidates exact source identity against frozen work.
/// No truncation of the selected summary or its remaining transcript is permitted.
pub fn project_summary(
    work: &Work,
    selection: ProviderSelection,
    summary: &ContextSummary,
) -> Result<crate::ProviderRequest, crate::ProviderFailure> {
    project_summary_reserved(work, selection, summary, 0, 0)
}

pub(crate) fn project_summary_reserved(
    work: &Work,
    selection: ProviderSelection,
    summary: &ContextSummary,
    reserved_entries: usize,
    reserved_bytes: usize,
) -> Result<crate::ProviderRequest, crate::ProviderFailure> {
    let invalid = || crate::ProviderFailure::new(crate::ProviderErrorKind::InvalidRequest);
    let limit = || crate::ProviderFailure::new(crate::ProviderErrorKind::Limit);
    if summary.basis.agent_id != work.agent.id {
        return Err(invalid());
    }
    let count = summary.basis.source_ids.len();
    if count > work.messages.len() {
        return Err(invalid());
    }
    let mut original = source_identity(
        &work.agent.id,
        summary.basis.generation,
        work.messages[..count].to_vec(),
    )
    .map_err(|_| invalid())?;
    original
        .basis
        .branch_id
        .clone_from(&summary.basis.branch_id);
    original
        .basis
        .branch_ancestry
        .clone_from(&summary.basis.branch_ancestry);
    if original.basis != summary.basis {
        return Err(invalid());
    }
    let text = summary_text(summary).map_err(|_| invalid())?;
    let suffix = &work.messages[count..];
    if suffix.len() >= crate::MAX_CONTEXT_ENTRIES.saturating_sub(reserved_entries) {
        return Err(limit());
    }
    let mut remaining = work.clone();
    remaining.messages = suffix.to_vec();
    let mut request = crate::provider::project_reserved(
        &remaining,
        selection,
        reserved_entries + 1,
        reserved_bytes + text.len(),
    )?;
    if request.context.len() != suffix.len() {
        return Err(limit());
    }
    request.context.insert(
        0,
        crate::ContextMessage {
            role: crate::ContextRole::Summary,
            text,
        },
    );
    if !crate::provider::valid_context(&request.context) {
        return Err(limit());
    }
    Ok(request)
}
