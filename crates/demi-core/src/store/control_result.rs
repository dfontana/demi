//! One wire budget for all control replies, including delayed waits and replay.
//! Only descriptive text may be excerpted; identity, accepted effects and outcome
//! metadata are never replaced by an error. Lists paginate before serialization.
use super::*;
use crate::provider::{MAX_ORDINARY_MESSAGE_BYTES, ToolResult};

pub(super) const WORKER_OMITTED: &str = "\n[worker output omitted; inspect worker transcript]";
const DETAIL_OMITTED: &str = "\n[model error detail omitted; use task_models and follow next_offset for eligible identities]";
const INPUT_OMITTED: &str =
    "\n[owner answer excerpt omitted; inspect input_answer mail for the full answer]";

pub(super) fn fits(call_id: &str, result: &Value) -> Result<bool> {
    Ok(serde_json::to_vec(&ToolResult {
        call_id: call_id.into(),
        text: result.to_string(),
    })?
    .len()
        <= MAX_ORDINARY_MESSAGE_BYTES)
}

pub(super) fn encode(call_id: &str, mut result: Value) -> Result<String> {
    if !fits(call_id, &result)? {
        let (field, marker) = if result.get("detail").is_some_and(Value::is_string) {
            ("detail", DETAIL_OMITTED)
        } else if result.get("text").is_some_and(Value::is_string) {
            let marker = if result["status"] == "answered" {
                INPUT_OMITTED
            } else {
                WORKER_OMITTED
            };
            ("text", marker)
        } else {
            anyhow::bail!("control result metadata exceeds wire budget");
        };
        let original = result[field].as_str().expect("checked").to_owned();
        result[field] = json!(marker);
        ensure!(
            fits(call_id, &result)?,
            "control result metadata exceeds wire budget"
        );
        // Search Unicode boundaries against the COMPLETE nested wire value.
        // This includes JSON-in-JSON escaping, wrappers, IDs and the marker.
        let boundaries = original
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(original.len()))
            .collect::<Vec<_>>();
        let (mut low, mut high) = (0, boundaries.len() - 1);
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            result[field] = json!(format!("{}{marker}", &original[..boundaries[mid]]));
            if fits(call_id, &result)? {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        result[field] = json!(format!("{}{marker}", &original[..boundaries[low]]));
    }
    ensure!(
        fits(call_id, &result)?,
        "control result exceeds wire budget"
    );
    Ok(result.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts_use_actual_protocol_json_bytes_and_preserve_all_metadata() {
        for call_id in ["call".into(), "\\\"界".repeat(25)] {
            for scalar in ['a', '\u{1}', '\n', '\\', '"', '界', '🦀'] {
                for count in [1, 2048, 4096, 12288, 35000] {
                    let original = scalar.to_string().repeat(count);
                    for field in ["detail", "text"] {
                        let mut value = json!({"child_id":"exact-worker","task_epoch":17,"task_attempt":2,"run_id":"exact-run","generation":9,"status":"completed"});
                        value[field] = json!(original);
                        let encoded = encode(&call_id, value.clone()).unwrap();
                        let result: Value = serde_json::from_str(&encoded).unwrap();
                        let mut metadata = result.clone();
                        metadata[field] = json!(original);
                        assert_eq!(metadata, value);
                        let wire = serde_json::to_vec(&ToolResult {
                            call_id: call_id.clone(),
                            text: encoded.clone(),
                        })
                        .unwrap();
                        assert!(wire.len() <= MAX_ORDINARY_MESSAGE_BYTES);
                        assert_eq!(encode(&call_id, value).unwrap(), encoded);
                        let excerpt = result[field].as_str().unwrap();
                        let marker = if field == "detail" {
                            DETAIL_OMITTED
                        } else {
                            WORKER_OMITTED
                        };
                        if let Some(prefix) = excerpt.strip_suffix(marker) {
                            assert!(original.starts_with(prefix));
                            assert!(prefix.len() < original.len());
                            // Maximal prefix, not a guessed raw-text allowance.
                            let next = original[prefix.len()..].chars().next().unwrap();
                            let mut larger = result.clone();
                            larger[field] = json!(format!("{prefix}{next}{marker}"));
                            assert!(!fits(&call_id, &larger).unwrap());
                        } else {
                            assert_eq!(excerpt, original);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn product_metadata_maxima_fit_without_losing_acceptance_or_provenance() {
        let call_id = "\\".repeat(128);
        let id = "01234567-89ab-cdef-0123-456789abcdef";
        let model = json!({"selection":{"provider":"\u{1}".repeat(128),"model":"\u{1}".repeat(128)},"thinking":"minimal","minimum_context_window":u32::MAX});
        // Maximal JSON-in-JSON escaping under TaskExecution's 4 KiB wire
        // path budget. Ordinary paths retain their full 1 KiB raw allowance.
        let cwd = format!("/{}a", "\u{1}".repeat(584));
        assert_eq!(
            serde_json::to_vec(&serde_json::to_string(&cwd).unwrap())
                .unwrap()
                .len(),
            4096
        );
        crate::tasks::TaskExecution {
            cwd: cwd.clone().into(),
        }
        .validate()
        .unwrap();
        let execution = json!({"cwd":cwd});
        let origin = json!({"root_id":id,"agent_id":id,"run_id":id,"generation":i64::MAX,"task_epoch":i64::MAX,"task_attempt":i64::MAX,"role":"emissary","execution":execution});
        let limits = json!({"concurrent":32,"fanout":32});
        // System task/run identities are UUIDs. Model identities are bounded to
        // 128 bytes each; use escaping worse than the production ASCII pool.
        let receipt = json!({"child_id":id,"task_epoch":i64::MAX,"task_attempt":1,"status":"accepted","role":"worker"});
        let assignment = json!({"agent_id":id,"task_epoch":i64::MAX,"task_attempt":i64::MAX,"role":"advisor","model":model,"execution":execution,"assigned_by":id,"call_id":call_id,"origin":origin});
        for value in [
            json!({"receipts":vec![receipt;32],"acceptance_not_completion":true}),
            json!({"tasks":[{"worker_id":id,"agent_state":"needs_attention","known_attempt":true,"task_epoch":i64::MAX,"task_attempt":i64::MAX,"assignment":assignment,"result":{"status":"completed","text":null,"text_omitted":"Inspect this worker's transcript for the recorded result","run_id":id,"generation":i64::MAX}}],"limits":limits,"next_offset":256}),
            json!({"error":"capacity_exceeded","request_id":i64::MAX,"decision":"pending","requested":limits,"limits":limits,"ceiling":32,"guidance":"No tasks accepted."}),
            json!({"capacity_request":i64::MAX,"decision":"permitted","limits":limits,"origin":origin,"call_id":call_id,"guidance":"No tasks were automatically replayed."}),
            json!({"status":"accepted","target_id":id}),
            json!({"child_id":id,"task_epoch":i64::MAX,"task_attempt":i64::MAX,"status":"pending","guidance":"Foreground remains available."}),
        ] {
            assert!(fits(&call_id, &value).unwrap());
            assert_eq!(encode(&call_id, value.clone()).unwrap(), value.to_string());
        }
    }

    #[test]
    fn fixed_receipts_and_decisions_are_unchanged_and_answers_are_truthful_excerpts() {
        for value in [
            json!({"receipts":[{"child_id":"worker","task_epoch":1,"task_attempt":1,"status":"accepted"}],"acceptance_not_completion":true}),
            json!({"status":"accepted","target_id":"worker"}),
            json!({"error":"capacity_exceeded","request_id":123,"decision":"pending","requested":{"concurrent":32,"fanout":32}}),
            json!({"error":"invalid_arguments"}),
        ] {
            assert_eq!(encode("call", value.clone()).unwrap(), value.to_string());
        }
        let answer = json!({"status":"answered","text":"\u{1}".repeat(4096)});
        let encoded = encode("call", answer).unwrap();
        let decoded: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded["status"], "answered");
        assert!(decoded["text"].as_str().unwrap().ends_with(INPUT_OMITTED));
        assert!(fits("call", &decoded).unwrap());
    }
}
