//! Consume a bridge witness for an intact, directly executed director wait
//! result. Neither a tool's name alone nor tool-authored result metadata can
//! mark a source. The marker comes from the registered bridge's result hook.

use std::collections::HashMap;

use demi_protocol::ids::AgentId;
use demi_protocol::meta::{ProjectReplyContext, ProjectResultProvenance};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

const STATUS_KEY: &str = "demi.project_wait.v1";
pub(super) const WAIT: &str = "wait";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Marker {
    tool_call_id: String,
    project_result: ProjectResultProvenance,
    sha256: String,
}

#[derive(Default)]
pub(super) struct WaitSources {
    calls: HashMap<String, Call>,
}

enum Call {
    Started,
    Marked(Marker),
    Invalid,
}

impl WaitSources {
    pub(super) fn clear(&mut self) {
        self.calls.clear();
    }

    pub(super) fn marker(&mut self, r: &Value, root: &AgentId, witnessed_run: bool) -> bool {
        if r["type"] != "extension_ui_request"
            || r["method"] != "setStatus"
            || r["statusKey"] != STATUS_KEY
        {
            return false;
        }
        let parsed = r["statusText"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Marker>(text).ok());
        if witnessed_run
            && let Some(marker) = parsed
            && let Some(call) = self.calls.get_mut(&marker.tool_call_id)
        {
            *call = if matches!(call, Call::Started)
                && &marker.project_result.root_id == root
                && &marker.project_result.lead_id != root
                && !marker.project_result.lead_id.0.is_empty()
            {
                Call::Marked(marker)
            } else {
                Call::Invalid
            };
        } else {
            // A malformed or uncorrelated marker can't stand for any call.
            self.clear();
        }
        true
    }

    pub(super) fn observe(
        &mut self,
        r: &Value,
        witnessed_run: bool,
    ) -> Option<ProjectReplyContext> {
        if !witnessed_run {
            self.clear();
            return None;
        }
        let id = r["toolCallId"].as_str().filter(|id| !id.is_empty())?;
        match r["type"].as_str()? {
            "tool_execution_start" if direct_wait(r) => {
                self.calls
                    .entry(id.to_owned())
                    .and_modify(|c| *c = Call::Invalid)
                    .or_insert(Call::Started);
            }
            "tool_execution_start" => {
                if let Some(call) = self.calls.get_mut(id) {
                    *call = Call::Invalid;
                }
            }
            "tool_execution_end" => {
                let call = self.calls.get_mut(id)?;
                let Call::Marked(marker) = std::mem::replace(call, Call::Invalid) else {
                    return None;
                };
                if direct_wait(r) && r["isError"] == false {
                    let text = single_text(&r["result"]["content"])?;
                    if marker.sha256 == format!("{:x}", Sha256::digest(text.as_bytes())) {
                        return Some(ProjectReplyContext {
                            project: marker.project_result,
                            source_id: marker.tool_call_id,
                        });
                    }
                }
            }
            _ => {}
        }
        None
    }
}

pub(super) fn single_text(content: &Value) -> Option<&str> {
    let [block] = content.as_array()?.as_slice() else {
        return None;
    };
    let text = block["text"].as_str()?;
    (block["type"] == "text" && !text.trim().is_empty()).then_some(text)
}

fn direct_wait(r: &Value) -> bool {
    r["toolName"] == WAIT && r["parentToolCallId"].is_null()
}
