//! Host-neutral Process wire input, bounded observations and cooperative stop.
//! No OS execution or ambient authority lives in the kernel.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{
    ParkedDispatch, Store,
    provider::{ProviderResponse, ToolResult},
};

pub const OPERATION: &str = "run_process";
pub const MAX_ARGUMENT_BYTES: usize = 2048;
pub const STREAM_CAPTURE_BYTES: usize = 4096;
pub const STREAM_HALF_BYTES: usize = 2048;
pub const OUTPUT_LIMIT_BYTES: u64 = 1024 * 1024;
pub const SATURATED_COUNT: u64 = OUTPUT_LIMIT_BYTES + 1;
pub const MAX_DATA_BYTES: usize = 16 * 1024;
pub const MAX_RESULT_MESSAGE_BYTES: usize = 36 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProcessArguments {
    pub executable: String,
    pub argv: Vec<String>,
    pub timeout_ms: u32,
}
// Serde's struct visitor also accepts positional sequences. Require a map before
// delegating to the original strict visitor; never round-trip through Value and
// erase duplicate (including escaped duplicate) keys.
fn deserialize_object<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            map: M,
        ) -> std::result::Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(Object(std::marker::PhantomData))
}
impl<'de> Deserialize<'de> for ProcessArguments {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            executable: String,
            argv: Vec<String>,
            timeout_ms: u32,
        }
        let fields: Fields = deserialize_object(deserializer)?;
        Ok(Self {
            executable: fields.executable,
            argv: fields.argv,
            timeout_ms: fields.timeout_ms,
        })
    }
}
impl ProcessArguments {
    /// Strict, bounded JSON object: no unknown/duplicate fields or trailing input.
    pub fn parse(json: &str) -> Result<Self> {
        ensure!(
            json.len() <= MAX_ARGUMENT_BYTES,
            "invalid process arguments"
        );
        let value: Self =
            serde_json::from_str(json).map_err(|_| anyhow::anyhow!("invalid process arguments"))?;
        value.validate()?;
        Ok(value)
    }
    pub fn validate(&self) -> Result<()> {
        let path = &self.executable;
        ensure!(
            path.starts_with('/')
                && path.len() <= 128
                && path.len() > 1
                && !path.chars().any(char::is_control)
                && path[1..]
                    .split('/')
                    .all(|part| !part.is_empty() && part != "." && part != "..")
                && self.argv.len() <= 32
                && self
                    .argv
                    .iter()
                    .all(|a| a.len() <= 512 && !a.contains('\0'))
                && self.argv.iter().map(String::len).sum::<usize>() <= 1024
                && (1..=300_000).contains(&self.timeout_ms),
            "invalid process arguments"
        );
        Ok(())
    }
}
pub fn parse_arguments(json: &str) -> Result<ProcessArguments> {
    ProcessArguments::parse(json)
}

pub(crate) fn valid_proposal(response: &ProviderResponse) -> bool {
    crate::native::valid_proposal(response)
        && response.tool_calls[0].name == OPERATION
        && ProcessArguments::parse(&response.tool_calls[0].arguments_json).is_ok()
}

/// Runtime-owned request flag. Only the runtime can create/request it; native
/// hosts may clone it into their joined blocking worker. It is not authority.
#[derive(Clone)]
pub struct ProcessStop(Arc<AtomicBool>);
impl ProcessStop {
    pub fn is_requested(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
    pub(crate) fn request(&self) {
        self.0.store(true, Ordering::Release);
    }
}

#[async_trait]
pub trait ApprovedProcessHost: Send + Sync + 'static {
    /// Borrow the winning receipt and join ALL execution/cleanup before returning.
    /// Never finalize it; runtime owns completion and conservative error fencing.
    /// If infrastructure fails after complete observation, return a validated
    /// `ProcessCompletionFailure`: runtime must fence, then retain evidence only.
    async fn execute(
        &self,
        store: &Store,
        dispatch: &ParkedDispatch,
        stop: ProcessStop,
    ) -> Result<ProcessObservation>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessTermination {
    Exited { code: u8 },
    Signaled { signal: u8 },
    TimedOut,
    OutputLimit,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStream {
    pub head: Vec<u8>,
    pub tail: Vec<u8>,
    pub total_bytes: u64,
    pub count_saturated: bool,
}
impl ProcessStream {
    fn validate(&self) -> Result<()> {
        let count = self.total_bytes;
        ensure!(
            count <= SATURATED_COUNT
                && self.count_saturated == (count == SATURATED_COUNT)
                && self.head.len() == count.min(STREAM_HALF_BYTES as u64) as usize
                && self.tail.len()
                    == count
                        .saturating_sub(STREAM_HALF_BYTES as u64)
                        .min(STREAM_HALF_BYTES as u64) as usize,
            "invalid process observation"
        );
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessObservation {
    pub termination: ProcessTermination,
    pub stdout: ProcessStream,
    pub stderr: ProcessStream,
}
impl ProcessObservation {
    pub fn validate(&self) -> Result<()> {
        self.stdout.validate()?;
        self.stderr.validate()?;
        valid_termination(
            &self.termination,
            self.stdout.total_bytes + self.stderr.total_bytes,
        )?;
        Ok(())
    }
}
/// Infrastructure failed despite completely observed execution. This is never
/// model authority or a publishable result: runtime must fence before recording
/// execution evidence. Both diagnostic formats are fixed and omit all captures.
pub struct ProcessCompletionFailure(ProcessObservation);
impl ProcessCompletionFailure {
    pub fn new(observation: ProcessObservation) -> Result<Self> {
        observation.validate()?;
        Ok(Self(observation))
    }
    pub(crate) fn into_observation(self) -> ProcessObservation {
        self.0
    }
}
impl std::fmt::Display for ProcessCompletionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("process completion unavailable; execution observed")
    }
}
impl std::fmt::Debug for ProcessCompletionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
impl std::error::Error for ProcessCompletionFailure {}

fn valid_termination(termination: &ProcessTermination, count: u64) -> Result<()> {
    ensure!(
        match termination {
            ProcessTermination::Signaled { signal } =>
                (1..=64).contains(signal) && count <= OUTPUT_LIMIT_BYTES,
            ProcessTermination::Exited { .. } => count <= OUTPUT_LIMIT_BYTES,
            ProcessTermination::OutputLimit => count > OUTPUT_LIMIT_BYTES,
            ProcessTermination::TimedOut => true,
        },
        "invalid process observation"
    );
    Ok(())
}

// Separate strict provider projection: raw bytes never go through JSON arrays.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputStream {
    encoding: String,
    head: String,
    tail: String,
    total_bytes: u64,
    count_saturated: bool,
    omitted: bool,
    display_truncated: bool,
}
impl OutputStream {
    fn from_stream(stream: &ProcessStream) -> Self {
        Self {
            encoding: "utf-8-lossy".into(),
            head: String::from_utf8_lossy(&stream.head).into_owned(),
            tail: String::from_utf8_lossy(&stream.tail).into_owned(),
            total_bytes: stream.total_bytes,
            count_saturated: stream.count_saturated,
            omitted: stream.total_bytes > STREAM_CAPTURE_BYTES as u64,
            display_truncated: false,
        }
    }
    fn valid(&self) -> bool {
        let head_max = self.total_bytes.min(STREAM_HALF_BYTES as u64) as usize * 3;
        let tail_max = self
            .total_bytes
            .saturating_sub(STREAM_HALF_BYTES as u64)
            .min(STREAM_HALF_BYTES as u64) as usize
            * 3;
        self.encoding == "utf-8-lossy"
            && self.total_bytes <= SATURATED_COUNT
            && self.count_saturated == (self.total_bytes == SATURATED_COUNT)
            && self.head.len() <= head_max
            && self.tail.len() <= tail_max
            && self.omitted
                == (self.total_bytes > STREAM_CAPTURE_BYTES as u64 || self.display_truncated)
            && if self.display_truncated {
                self.total_bytes > 0
            } else {
                self.head.len() >= head_max / 3 && self.tail.len() >= tail_max / 3
            }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputData {
    version: String,
    #[serde(deserialize_with = "deserialize_object")]
    termination: ProcessTermination,
    command_succeeded: bool,
    #[serde(deserialize_with = "deserialize_object")]
    stdout: OutputStream,
    #[serde(deserialize_with = "deserialize_object")]
    stderr: OutputStream,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputEnvelope<'a> {
    untrusted: bool,
    #[serde(borrow)]
    data: &'a serde_json::value::RawValue,
}

/// Validate the exact bounded untrusted Process result, not an arbitrary JSON blob.
pub fn valid_result(text: &str) -> bool {
    if text.len() > MAX_RESULT_MESSAGE_BYTES || !text.trim_start().starts_with('{') {
        return false;
    }
    let Ok(envelope) = serde_json::from_str::<OutputEnvelope<'_>>(text) else {
        return false;
    };
    if !envelope.untrusted
        || envelope.data.get().len() > MAX_DATA_BYTES
        || !envelope.data.get().trim_start().starts_with('{')
    {
        return false;
    }
    let Ok(data) = serde_json::from_str::<OutputData>(envelope.data.get()) else {
        return false;
    };
    data.version == "process-result-v1"
        && data.command_succeeded
            == matches!(data.termination, ProcessTermination::Exited { code: 0 })
        && data.stdout.valid()
        && data.stderr.valid()
        && valid_termination(
            &data.termination,
            data.stdout.total_bytes + data.stderr.total_bytes,
        )
        .is_ok()
}

/// Encode only validated, completely observed execution. Shrinking display keeps
/// omission explicit; counts always describe original observed bytes.
pub fn result_text(observation: &ProcessObservation, call_id: &str) -> Result<String> {
    observation.validate()?;
    ensure!(
        !call_id.is_empty() && call_id.len() <= 128 && !call_id.chars().any(char::is_control),
        "invalid process result"
    );
    let mut data = OutputData {
        version: "process-result-v1".into(),
        termination: observation.termination.clone(),
        command_succeeded: matches!(
            observation.termination,
            ProcessTermination::Exited { code: 0 }
        ),
        stdout: OutputStream::from_stream(&observation.stdout),
        stderr: OutputStream::from_stream(&observation.stderr),
    };
    loop {
        let json =
            serde_json::to_string(&data).map_err(|_| anyhow::anyhow!("invalid process result"))?;
        let text = format!("{{\"untrusted\":true,\"data\":{json}}}");
        if json.len() <= MAX_DATA_BYTES
            && serde_json::to_string(&ToolResult {
                call_id: call_id.into(),
                text: text.clone(),
            })?
            .len()
                <= MAX_RESULT_MESSAGE_BYTES
        {
            ensure!(valid_result(&text), "invalid process result");
            return Ok(text);
        }
        // Remove one bounded chunk from the largest displayed segment on a UTF-8
        // boundary. Never truncate serialized JSON, a call ID or typed metadata.
        let (which, _) = [
            &data.stdout.head,
            &data.stdout.tail,
            &data.stderr.head,
            &data.stderr.tail,
        ]
        .iter()
        .enumerate()
        .max_by_key(|(_, s)| s.len())
        .expect("four streams");
        let stream = if which < 2 {
            &mut data.stdout
        } else {
            &mut data.stderr
        };
        let string = if which % 2 == 0 {
            &mut stream.head
        } else {
            &mut stream.tail
        };
        ensure!(!string.is_empty(), "invalid process result");
        if which % 2 == 0 {
            let mut end = string.len().saturating_sub(256);
            while !string.is_char_boundary(end) {
                end -= 1;
            }
            string.truncate(end);
        } else {
            // Preserve the final suffix when shortening a tail capture.
            let mut start = 256.min(string.len());
            while !string.is_char_boundary(start) {
                start += 1;
            }
            string.drain(..start);
        }
        stream.display_truncated = true;
        stream.omitted = true;
    }
}
