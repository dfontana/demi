//! Ordinary native filesystem tools for trusted in-process DMI-031 tasks.
//!
//! This adapter deliberately uses ordinary OS-user path authority: `cwd` only resolves
//! relative paths. Absolute paths and `..` may address anything the OS user can access.
//! This is not the older confined `readonly::Workspace`/`file_edit` API and is not a
//! sandbox. Emissary access is controlled by the core `NativeRole`/`NativeAccess` policy.
//!
//! Reads are paged in byte offsets; binary pages are base64 and text pages are UTF-8.
//! Directory listings and recursive literal search return bounded pages. `write_file`
//! creates only (including nested parents); `edit_file` replaces one exact UTF-8 snippet
//! after verifying that it occurs once, and rechecks the whole observed file immediately
//! before atomic rename. A detected mismatch is reported as `stale_target`. This ordinary
//! read/verify/rename sequence is not strict filesystem CAS: another writer can still race
//! after the final check. New files are mode 0600; replacement retains permission bits
//! where possible. Ownership, ACLs, extended attributes and other platform metadata are
//! not copied. Filesystem I/O
//! runs on joined blocking workers; cancellation requests stop at safe checkpoints and
//! cannot roll back an operation that has already been published.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Result, anyhow, ensure};
use async_trait::async_trait;
use demi_core::{
    Store,
    native::{MAX_OUTPUT_BYTES, NativeToolError, NativeToolResult},
    native_policy::{NativeAccess, NativeStop, NativeTaskHost, NativeTool, NativeToolDispatch},
    provider::{ProposedToolCall, ToolDefinition},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std_mpsc::TryRecvError;
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
};

const MAX_ARGUMENT_BYTES: usize = 7 * 1024;
const MAX_PATH_BYTES: usize = 1024;
const MAX_READ_BYTES: usize = 8 * 1024;
const MAX_RESULT_BYTES: usize = MAX_OUTPUT_BYTES;
const DEFAULT_LIST_ENTRIES: usize = 50;
const MAX_LIST_ENTRIES: usize = 100;
const DEFAULT_SEARCH_HITS: usize = 32;
const MAX_SEARCH_HITS: usize = 100;
const DEFAULT_SEARCH_DEPTH: usize = 8;
const MAX_SEARCH_DEPTH: usize = 12;
const DEFAULT_SEARCH_FILES: usize = 256;
const MAX_SEARCH_FILES: usize = 2048;
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SEARCH_EXCERPT_BYTES: usize = 256;
const MAX_EDIT_FILE_BYTES: u64 = 64 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Uses the opaque dispatch's assigned directory, never host/process cwd.
/// Absolute and outside paths remain ordinary OS-user authority.
#[derive(Debug, Clone, Default)]
pub struct NativeFileHost;

/// Blocking filesystem work asks the async host to revalidate its opaque dispatch
/// at publication boundaries. SQLite remains on its dedicated worker thread.
struct FileGate {
    mode: GateMode,
}

enum GateMode {
    Runtime {
        requests: mpsc::UnboundedSender<oneshot::Sender<bool>>,
        handle: Handle,
    },
    #[cfg(test)]
    Local,
}

struct JoinedFileWorker {
    join: Option<JoinHandle<()>>,
    boundary_rx: mpsc::UnboundedReceiver<oneshot::Sender<bool>>,
    result_rx: std_mpsc::Receiver<Result<NativeToolResult>>,
}

impl JoinedFileWorker {
    fn join(&mut self) -> bool {
        self.join.take().is_none_or(|join| join.join().is_ok())
    }
}

impl Drop for JoinedFileWorker {
    fn drop(&mut self) {
        // If the host future is dropped, release any blocking worker waiting for a
        // live-check response, then join it synchronously rather than detaching I/O.
        self.boundary_rx.close();
        while let Ok(reply) = self.boundary_rx.try_recv() {
            drop(reply);
        }
        let _ = self.join();
    }
}

impl FileGate {
    fn runtime(requests: mpsc::UnboundedSender<oneshot::Sender<bool>>, handle: Handle) -> Self {
        Self {
            mode: GateMode::Runtime { requests, handle },
        }
    }

    #[cfg(test)]
    fn local() -> Self {
        Self {
            mode: GateMode::Local,
        }
    }

    fn live(&self, stop: &NativeStop) -> bool {
        if stop.is_requested() {
            return false;
        }
        match &self.mode {
            #[cfg(test)]
            GateMode::Local => true,
            GateMode::Runtime { requests, handle } => {
                let (reply, response) = oneshot::channel();
                if requests.send(reply).is_err() {
                    return false;
                }
                handle.block_on(async { response.await.unwrap_or(false) }) && !stop.is_requested()
            }
        }
    }
}

impl NativeFileHost {
    pub fn new() -> Self {
        Self
    }

    /// Fixed provider definitions; all three reads are Inspect and both mutations Work.
    pub fn tools(&self) -> Vec<NativeTool> {
        tool_definitions()
    }
}

/// Fixed DMI-035 model-facing definitions, independent of any path or root selection.
pub fn tool_definitions() -> Vec<NativeTool> {
    [
        (
            "read_file",
            "Read a file page by byte offset; text is UTF-8, binary is base64. Use next_offset when truncated.",
            r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string","maxLength":1024},"offset":{"type":"integer","minimum":0},"max_bytes":{"type":"integer","minimum":1,"maximum":8192}},"required":["path"]}"#,
            NativeAccess::Inspect,
        ),
        (
            "list_files",
            "List one directory in sorted pages. Pass next_after as after to continue.",
            r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string","maxLength":1024},"after":{"type":"string"},"max_entries":{"type":"integer","minimum":1,"maximum":100}},"required":["path"]}"#,
            NativeAccess::Inspect,
        ),
        (
            "search_text",
            "Search literal UTF-8 text recursively. Continue with next_after path/line; if scan_limit_reached without a cursor, narrow path or raise max_files. Symlinks and files over 2 MiB are skipped.",
            r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string","maxLength":1024},"query":{"type":"string","minLength":1,"maxLength":512},"max_depth":{"type":"integer","minimum":0,"maximum":12},"max_hits":{"type":"integer","minimum":1,"maximum":100},"max_files":{"type":"integer","minimum":1,"maximum":2048},"after_path":{"type":"string"},"after_line":{"type":"integer","minimum":1}},"required":["path","query"]}"#,
            NativeAccess::Inspect,
        ),
        (
            "write_file",
            "Create a new mode-0600 file (never overwrites an existing target); creates missing parent directories. Encoding is utf8 or base64. Tool proposal size is bounded by the core 8 KiB proposal limit.",
            r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string","maxLength":1024},"content":{"type":"string"},"encoding":{"type":"string","enum":["utf8","base64"]}},"required":["path","content","encoding"]}"#,
            NativeAccess::Work,
        ),
        (
            "edit_file",
            "Replace one exact UTF-8 expected snippet in files up to 64 MiB. It must occur exactly once (or both file and expected are empty); optional expected_file checks the full current snapshot. Stale or ambiguous targets are rejected; not strict filesystem CAS.",
            r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string","maxLength":1024},"expected":{"type":"string"},"expected_file":{"type":"string"},"replacement":{"type":"string"}},"required":["path","expected","replacement"]}"#,
            NativeAccess::Work,
        ),
    ]
    .into_iter()
    .map(|(name, description, parameters_json, access)| NativeTool {
        definition: ToolDefinition {
            name: name.into(),
            description: description.into(),
            parameters_json: parameters_json.into(),
        },
        access,
    })
    .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArguments {
    path: String,
    #[serde(default)]
    offset: u64,
    #[serde(default = "default_read_bytes")]
    max_bytes: usize,
}
fn default_read_bytes() -> usize {
    MAX_READ_BYTES
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    path: String,
    #[serde(default)]
    after: Option<String>,
    #[serde(default = "default_list_entries")]
    max_entries: usize,
}
fn default_list_entries() -> usize {
    DEFAULT_LIST_ENTRIES
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArguments {
    path: String,
    query: String,
    #[serde(default = "default_search_depth")]
    max_depth: usize,
    #[serde(default = "default_search_hits")]
    max_hits: usize,
    #[serde(default = "default_search_files")]
    max_files: usize,
    #[serde(default)]
    after_path: Option<String>,
    #[serde(default)]
    after_line: Option<usize>,
}
fn default_search_depth() -> usize {
    DEFAULT_SEARCH_DEPTH
}
fn default_search_hits() -> usize {
    DEFAULT_SEARCH_HITS
}
fn default_search_files() -> usize {
    DEFAULT_SEARCH_FILES
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArguments {
    path: String,
    content: String,
    encoding: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArguments {
    path: String,
    expected: String,
    #[serde(default)]
    expected_file: Option<String>,
    replacement: String,
}

#[derive(Serialize)]
struct ListEntry {
    name: String,
    kind: &'static str,
    size_bytes: Option<u64>,
}

#[derive(Serialize)]
struct SearchHit {
    path: String,
    line: usize,
    text: String,
    excerpt_truncated: bool,
}

#[derive(Serialize)]
struct SearchCursor {
    path: String,
    line: usize,
}

#[async_trait]
impl NativeTaskHost for NativeFileHost {
    async fn prepare_execution(
        &self,
        requested_cwd: Option<&str>,
        inherited: &demi_core::tasks::TaskExecution,
    ) -> std::result::Result<demi_core::tasks::TaskExecution, NativeToolError> {
        crate::task_execution::prepare(requested_cwd, inherited).await
    }

    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> Result<NativeToolResult> {
        let call = dispatch.call().clone();
        let request = match parse_request(&call) {
            Ok(request) => request,
            Err(error) => return Ok(NativeToolResult::Error(error)),
        };
        if stop.is_requested() {
            return Ok(NativeToolResult::Error(NativeToolError::Cancelled));
        }
        let (boundary_tx, boundary_rx) = mpsc::unbounded_channel();
        let gate = FileGate::runtime(boundary_tx, Handle::current());
        let execution = dispatch.context().execution.clone();
        let worker_stop = stop.clone();
        let (result_tx, result_rx) = std_mpsc::sync_channel(1);
        let join = match thread::Builder::new()
            .name("demi-native-file-io".into())
            .spawn(move || {
                let result = match crate::task_execution::validate(&execution) {
                    Ok(cwd) if gate.live(&worker_stop) => {
                        execute_request(cwd, request, &worker_stop, &gate)
                    }
                    Ok(_) => Ok(NativeToolResult::Error(NativeToolError::Cancelled)),
                    Err(error) => Ok(NativeToolResult::Error(error)),
                };
                let _ = result_tx.send(result);
            }) {
            Ok(join) => join,
            Err(_) => return Ok(NativeToolResult::Error(NativeToolError::Unavailable)),
        };
        let mut worker = JoinedFileWorker {
            join: Some(join),
            boundary_rx,
            result_rx,
        };
        let mut store_error = None;
        loop {
            match worker.result_rx.try_recv() {
                Ok(result) => {
                    if !worker.join() {
                        return Err(anyhow!("native file worker failed to join"));
                    }
                    if let Some(error) = store_error {
                        return Err(error);
                    }
                    return result;
                }
                Err(TryRecvError::Disconnected) => {
                    if !worker.join() {
                        return Err(anyhow!("native file worker failed to join"));
                    }
                    return Err(anyhow!("native file worker returned no observation"));
                }
                Err(TryRecvError::Empty) => {}
            }
            tokio::select! {
                boundary = worker.boundary_rx.recv() => {
                    if let Some(reply) = boundary {
                        let live = if stop.is_requested() || store_error.is_some() {
                            false
                        } else {
                            match store.native_tool_live(dispatch).await {
                                Ok(live) => live,
                                Err(error) => {
                                    store_error = Some(error.context("native file dispatch liveness check failed"));
                                    false
                                }
                            }
                        };
                        let _ = reply.send(live && !stop.is_requested());
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
    }
}

enum Request {
    Read(ReadArguments),
    List(ListArguments),
    Search(SearchArguments),
    Write(WriteArguments),
    Edit(EditArguments),
}

fn parse_request(call: &ProposedToolCall) -> std::result::Result<Request, NativeToolError> {
    if call.arguments_json.len() > MAX_ARGUMENT_BYTES {
        return Err(NativeToolError::InvalidArguments);
    }
    let invalid = || NativeToolError::InvalidArguments;
    // Valid UTF-8 Unix names may contain control characters; JSON output escapes them.
    // NUL alone cannot occur in a filesystem path, so generated cursors remain valid.
    match call.name.as_str() {
        "read_file" => {
            let args: ReadArguments = parse(&call.arguments_json)?;
            valid_path_text(&args.path).map_err(|_| invalid())?;
            if !(1..=MAX_READ_BYTES).contains(&args.max_bytes) {
                return Err(NativeToolError::InvalidArguments);
            }
            Ok(Request::Read(args))
        }
        "list_files" => {
            let args: ListArguments = parse(&call.arguments_json)?;
            valid_path_text(&args.path).map_err(|_| invalid())?;
            if !(1..=MAX_LIST_ENTRIES).contains(&args.max_entries)
                || args
                    .after
                    .as_ref()
                    .is_some_and(|name| name.is_empty() || name.len() > 255 || name.contains('\0'))
            {
                return Err(invalid());
            }
            Ok(Request::List(args))
        }
        "search_text" => {
            let args: SearchArguments = parse(&call.arguments_json)?;
            valid_path_text(&args.path).map_err(|_| invalid())?;
            if args.query.is_empty()
                || args.query.len() > 512
                || args.query.contains('\0')
                || args.max_depth > MAX_SEARCH_DEPTH
                || !(1..=MAX_SEARCH_HITS).contains(&args.max_hits)
                || !(1..=MAX_SEARCH_FILES).contains(&args.max_files)
                || args
                    .after_path
                    .as_ref()
                    .is_some_and(|p| p.is_empty() || p.len() > MAX_PATH_BYTES || p.contains('\0'))
                || args.after_path.is_some() != args.after_line.is_some()
                || args.after_line == Some(0)
            {
                return Err(invalid());
            }
            Ok(Request::Search(args))
        }
        "write_file" => {
            let args: WriteArguments = parse(&call.arguments_json)?;
            valid_path_text(&args.path).map_err(|_| invalid())?;
            if !matches!(args.encoding.as_str(), "utf8" | "base64") {
                return Err(invalid());
            }
            Ok(Request::Write(args))
        }
        "edit_file" => {
            let args: EditArguments = parse(&call.arguments_json)?;
            valid_path_text(&args.path).map_err(|_| invalid())?;
            Ok(Request::Edit(args))
        }
        _ => Err(NativeToolError::Denied),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(arguments: &str) -> std::result::Result<T, NativeToolError> {
    serde_json::from_str(arguments).map_err(|_| NativeToolError::InvalidArguments)
}

fn valid_path_text(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && path.len() <= MAX_PATH_BYTES && !path.chars().any(char::is_control),
        "invalid path"
    );
    Ok(())
}

fn execute_request(
    cwd: &Path,
    request: Request,
    stop: &NativeStop,
    gate: &FileGate,
) -> Result<NativeToolResult> {
    if !gate.live(stop) {
        return Ok(cancelled());
    }
    match request {
        Request::Read(args) => read_file(cwd, args, stop),
        Request::List(args) => list_files(cwd, args, stop),
        Request::Search(args) => search_text(cwd, args, stop),
        Request::Write(args) => write_file(cwd, args, stop, gate),
        Request::Edit(args) => edit_file(cwd, args, stop, gate),
    }
}

fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn read_file(cwd: &Path, args: ReadArguments, stop: &NativeStop) -> Result<NativeToolResult> {
    if stop.is_requested() {
        return Ok(cancelled());
    }
    let path = resolve(cwd, &args.path);
    let mut file = match open_nonblocking(&path) {
        Ok(file) => file,
        Err(error) => return Ok(io_error(error)),
    };
    let metadata = match file.metadata() {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Ok(NativeToolResult::Error(NativeToolError::Denied)),
        Err(error) => return Ok(io_error(error)),
    };
    if stop.is_requested() {
        return Ok(cancelled());
    }
    if let Err(error) = file.seek(SeekFrom::Start(args.offset)) {
        return Ok(io_error(error));
    }
    let mut page = Vec::with_capacity(args.max_bytes.saturating_add(1));
    if let Err(error) = file
        .take((args.max_bytes as u64).saturating_add(1))
        .read_to_end(&mut page)
    {
        return Ok(io_error(error));
    }
    let has_extra = page.len() > args.max_bytes;
    if has_extra {
        page.truncate(args.max_bytes);
    }
    let mut returned = page.len();
    loop {
        let bytes = &page[..returned];
        let (encoding, data) = match std::str::from_utf8(bytes) {
            Ok(text) => ("utf8", json!({"text": text})),
            Err(_) => ("base64", json!({"data_base64": base64_encode(bytes)})),
        };
        let next_offset = args.offset.saturating_add(returned as u64);
        let truncated = has_extra || next_offset < metadata.len();
        let output = json!({
            "path": args.path,
            "encoding": encoding,
            "offset_bytes": args.offset,
            "bytes_returned": returned,
            "file_size_bytes_at_open": metadata.len(),
            "truncated": truncated,
            "next_offset": truncated.then_some(next_offset),
            "data": data,
        });
        if let Some(result) = output_result(output) {
            return Ok(result);
        }
        if returned == 0 {
            return Ok(NativeToolResult::Error(NativeToolError::Limit));
        }
        returned = returned.saturating_mul(3) / 4;
        if let Ok(text) = std::str::from_utf8(&page[..returned]) {
            returned = text.len();
        }
    }
}

fn list_files(cwd: &Path, args: ListArguments, stop: &NativeStop) -> Result<NativeToolResult> {
    if stop.is_requested() {
        return Ok(cancelled());
    }
    let directory = resolve(cwd, &args.path);
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => return Ok(io_error(error)),
    };
    let mut rows: Vec<(String, &'static str, Option<u64>)> = Vec::new();
    let mut unrepresentable_names = 0usize;
    for item in entries {
        if stop.is_requested() {
            return Ok(cancelled());
        }
        let item = match item {
            Ok(item) => item,
            Err(error) => return Ok(io_error(error)),
        };
        let name = match item.file_name().into_string() {
            Ok(name) => name,
            Err(_) => {
                unrepresentable_names += 1;
                continue;
            }
        };
        let kind = match item.file_type() {
            Ok(kind) if kind.is_dir() => "directory",
            Ok(kind) if kind.is_file() => "file",
            Ok(kind) if kind.is_symlink() => "symlink",
            Ok(_) => "other",
            Err(error) => return Ok(io_error(error)),
        };
        let size = if kind == "file" {
            item.metadata().ok().map(|metadata| metadata.len())
        } else {
            None
        };
        rows.push((name, kind, size));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let after = args.after.as_deref();
    let mut selected = Vec::with_capacity(args.max_entries);
    let mut has_more = false;
    for (name, kind, size) in rows {
        if after.is_some_and(|after| name.as_str() <= after) {
            continue;
        }
        if selected.len() == args.max_entries {
            has_more = true;
            break;
        }
        selected.push(ListEntry {
            name,
            kind,
            size_bytes: size,
        });
    }
    loop {
        let next_after = has_more
            .then(|| selected.last().map(|entry| entry.name.clone()))
            .flatten();
        let output = json!({
            "path": args.path,
            "entries": selected,
            "has_more": has_more,
            "next_after": next_after,
            "unrepresentable_names_skipped": unrepresentable_names,
            "ordering": "UTF-8 names sorted lexicographically",
        });
        if let Some(result) = output_result(output) {
            return Ok(result);
        }
        if selected.pop().is_none() {
            return Ok(NativeToolResult::Error(NativeToolError::Limit));
        }
        has_more = true;
    }
}

fn search_text(cwd: &Path, args: SearchArguments, stop: &NativeStop) -> Result<NativeToolResult> {
    if stop.is_requested() {
        return Ok(cancelled());
    }
    let root = resolve(cwd, &args.path);
    let root_metadata = match fs::metadata(&root) {
        Ok(metadata) => metadata,
        Err(error) => return Ok(io_error(error)),
    };
    if !root_metadata.is_file() && !root_metadata.is_dir() {
        return Ok(NativeToolResult::Error(NativeToolError::Denied));
    }

    // Collect a bounded candidate set first, then sort full relative paths. This makes
    // the `(path,line)` cursor stable across pages even with nested directories.
    let mut candidates = Vec::<(PathBuf, String)>::new();
    let mut unrepresentable_names = 0usize;
    let mut scan_limit_reached = false;
    if root_metadata.is_file() {
        candidates.push((root.clone(), args.path.clone()));
    } else {
        let mut stack = vec![(root.clone(), String::new(), 0usize)];
        'walk: while let Some((current, relative, depth)) = stack.pop() {
            if stop.is_requested() {
                return Ok(cancelled());
            }
            let directory_entries = match fs::read_dir(&current) {
                Ok(entries) => entries,
                Err(error) => return Ok(io_error(error)),
            };
            let mut entries = Vec::new();
            for entry in directory_entries {
                if stop.is_requested() {
                    return Ok(cancelled());
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => return Ok(io_error(error)),
                };
                entries.push(entry);
            }
            entries.sort_by_key(|entry| entry.file_name());
            let mut child_dirs = Vec::new();
            for entry in entries {
                if stop.is_requested() {
                    return Ok(cancelled());
                }
                let file_type = match entry.file_type() {
                    Ok(file_type) => file_type,
                    Err(error) => return Ok(io_error(error)),
                };
                let name = match entry.file_name().into_string() {
                    Ok(name) => name,
                    Err(_) => {
                        unrepresentable_names += 1;
                        continue;
                    }
                };
                let child_relative = if relative.is_empty() {
                    name
                } else {
                    format!("{relative}/{name}")
                };
                if child_relative.len() > MAX_PATH_BYTES {
                    unrepresentable_names += 1;
                    continue;
                }
                if file_type.is_dir() {
                    if depth < args.max_depth {
                        child_dirs.push((entry.path(), child_relative, depth + 1));
                    }
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                if candidates.len() == args.max_files {
                    scan_limit_reached = true;
                    break 'walk;
                }
                candidates.push((entry.path(), child_relative));
            }
            child_dirs.reverse();
            stack.extend(child_dirs);
        }
    }
    candidates.sort_by(|a, b| a.1.cmp(&b.1));

    let mut files_scanned = 0usize;
    let mut skipped_binary = 0usize;
    let mut skipped_large = 0usize;
    let mut hits = Vec::new();
    let mut has_more = false;
    let after = args.after_path.as_deref().zip(args.after_line);
    for (path, display_path) in &candidates {
        if stop.is_requested() {
            return Ok(cancelled());
        }
        files_scanned += 1;
        let outcome = match search_one_file(
            path,
            display_path,
            &args.query,
            after,
            &mut hits,
            args.max_hits,
            stop,
        ) {
            Ok(outcome) => outcome,
            Err(error) => return Ok(error),
        };
        match outcome {
            FileSearch::Binary => skipped_binary += 1,
            FileSearch::Large => skipped_large += 1,
            FileSearch::More => {
                has_more = true;
                break;
            }
            FileSearch::Cancelled => return Ok(cancelled()),
            FileSearch::Done => {}
        }
    }
    loop {
        let next_after = hits.last().map(|hit| SearchCursor {
            path: hit.path.clone(),
            line: hit.line,
        });
        let output = json!({
            "path": args.path,
            "query": args.query,
            "hits": &hits,
            "files_scanned": files_scanned,
            "skipped_binary_files": skipped_binary,
            "skipped_files_over_2_mib": skipped_large,
            "unrepresentable_paths_skipped": unrepresentable_names,
            "has_more": has_more || scan_limit_reached,
            "scan_limit_reached": scan_limit_reached,
            "next_after": next_after,
            "limits": {"max_files": args.max_files, "max_depth": args.max_depth, "file_bytes": MAX_SEARCH_FILE_BYTES},
        });
        if let Some(result) = output_result(output) {
            return Ok(result);
        }
        if hits.pop().is_none() {
            return Ok(NativeToolResult::Error(NativeToolError::Limit));
        }
        has_more = true;
    }
}

enum FileSearch {
    Done,
    Binary,
    Large,
    More,
    Cancelled,
}

fn search_one_file(
    path: &Path,
    display_path: &str,
    query: &str,
    after: Option<(&str, usize)>,
    hits: &mut Vec<SearchHit>,
    max_hits: usize,
    stop: &NativeStop,
) -> std::result::Result<FileSearch, NativeToolResult> {
    if stop.is_requested() {
        return Ok(FileSearch::Cancelled);
    }
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return Err(io_error(error)),
    };
    if metadata.len() > MAX_SEARCH_FILE_BYTES {
        return Ok(FileSearch::Large);
    }
    let bytes = match read_bounded_file(path, MAX_SEARCH_FILE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(FileSearch::Large),
        Err(error) => return Err(io_error(error)),
    };
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(_) => return Ok(FileSearch::Binary),
    };
    for (index, line) in text.lines().enumerate() {
        if stop.is_requested() {
            return Ok(FileSearch::Cancelled);
        }
        let line_number = index + 1;
        if after.is_some_and(|(after_path, after_line)| {
            display_path < after_path || (display_path == after_path && line_number <= after_line)
        }) {
            continue;
        }
        if !line.contains(query) {
            continue;
        }
        if hits.len() == max_hits {
            return Ok(FileSearch::More);
        }
        let excerpt = truncate_utf8(line, MAX_SEARCH_EXCERPT_BYTES);
        hits.push(SearchHit {
            path: display_path.to_owned(),
            line: line_number,
            text: excerpt.0,
            excerpt_truncated: excerpt.1,
        });
    }
    Ok(FileSearch::Done)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

fn write_file(
    cwd: &Path,
    args: WriteArguments,
    stop: &NativeStop,
    gate: &FileGate,
) -> Result<NativeToolResult> {
    let bytes = match args.encoding.as_str() {
        "utf8" => args.content.into_bytes(),
        "base64" => match base64_decode(&args.content) {
            Some(bytes) => bytes,
            None => return Ok(NativeToolResult::Error(NativeToolError::InvalidArguments)),
        },
        _ => return Ok(NativeToolResult::Error(NativeToolError::InvalidArguments)),
    };
    let target = resolve(cwd, &args.path);
    if stop.is_requested() {
        return Ok(cancelled());
    }
    match fs::symlink_metadata(&target) {
        Ok(_) => {
            return Ok(stale(
                "already_exists",
                "write_file creates only and will not overwrite an existing path",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Ok(io_error(error)),
    }
    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("target has no parent"))?;
    if stop.is_requested() {
        return Ok(cancelled());
    }
    if let Err(error) = fs::create_dir_all(parent) {
        return Ok(io_error(error));
    }
    if stop.is_requested() {
        return Ok(cancelled());
    }
    let (mut file, temp) = match create_temp(parent) {
        Ok(pair) => pair,
        Err(error) => return Ok(io_error(error)),
    };
    if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        return Ok(io_error(error));
    }
    drop(file);
    if !gate.live(stop) {
        return Ok(cancelled());
    }
    // A hard link publishes the fully written inode atomically without replacing a
    // file that appeared after the initial existence check. The temp name is removed
    // only after publication. This is shared Unix behavior, not path confinement.
    if let Err(error) = fs::hard_link(&temp.path, &target) {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            return Ok(stale(
                "already_exists",
                "target appeared before create completed",
            ));
        }
        return Ok(io_error(error));
    }
    let temp_cleanup = if fs::remove_file(&temp.path).is_ok() {
        temp.disarm();
        "confirmed"
    } else {
        "not_confirmed"
    };
    let directory_synced = sync_directory(parent).is_ok();
    Ok(output_result(json!({
        "ok": true,
        "effect_applied": true,
        "path": args.path,
        "bytes_written": bytes.len(),
        "created": true,
        "mode": "0600",
        "temporary_cleanup": temp_cleanup,
        "directory_sync": if directory_synced {"confirmed"} else {"not_confirmed"},
    }))
    .unwrap_or(NativeToolResult::Error(NativeToolError::Limit)))
}

fn edit_file(
    cwd: &Path,
    args: EditArguments,
    stop: &NativeStop,
    gate: &FileGate,
) -> Result<NativeToolResult> {
    let target = resolve(cwd, &args.path);
    if stop.is_requested() {
        return Ok(cancelled());
    }
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.file_type().is_file() => metadata,
        Ok(_) => return Ok(NativeToolResult::Error(NativeToolError::Denied)),
        Err(error) => return Ok(io_error(error)),
    };
    if metadata.len() > MAX_EDIT_FILE_BYTES {
        return Ok(NativeToolResult::Error(NativeToolError::Limit));
    }
    let before = match read_bounded_file(&target, MAX_EDIT_FILE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(NativeToolResult::Error(NativeToolError::Limit)),
        Err(error) => return Ok(io_error(error)),
    };
    let text = match std::str::from_utf8(&before) {
        Ok(text) => text,
        Err(_) => return Ok(NativeToolResult::Error(NativeToolError::Unavailable)),
    };
    if args
        .expected_file
        .as_deref()
        .is_some_and(|expected| expected != text)
    {
        return Ok(stale(
            "stale_target",
            "current file differs from expected_file; reread before editing",
        ));
    }
    let offsets: Vec<usize> = if args.expected.is_empty() {
        if before.is_empty() {
            vec![0]
        } else {
            Vec::new()
        }
    } else {
        text.char_indices()
            .filter_map(|(index, _)| text[index..].starts_with(&args.expected).then_some(index))
            .take(2)
            .collect()
    };
    if offsets.len() != 1 {
        return Ok(stale(
            if offsets.is_empty() {
                "stale_target"
            } else {
                "ambiguous_target"
            },
            if offsets.is_empty() {
                "expected text was not found; reread the current file before editing"
            } else {
                "expected text occurs more than once; use a more precise expected snippet"
            },
        ));
    }
    let at = offsets[0];
    let end = at + args.expected.len();
    let mut replacement = Vec::with_capacity(
        before
            .len()
            .saturating_sub(args.expected.len())
            .saturating_add(args.replacement.len()),
    );
    replacement.extend_from_slice(&before[..at]);
    replacement.extend_from_slice(args.replacement.as_bytes());
    replacement.extend_from_slice(&before[end..]);
    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("target has no parent"))?;
    if stop.is_requested() {
        return Ok(cancelled());
    }
    let (mut staged, temp) = match create_temp(parent) {
        Ok(pair) => pair,
        Err(error) => return Ok(io_error(error)),
    };
    if let Err(error) = staged
        .write_all(&replacement)
        .and_then(|()| staged.sync_all())
        .and_then(|()| staged.set_permissions(metadata.permissions()))
        .and_then(|()| staged.sync_all())
    {
        return Ok(io_error(error));
    }
    drop(staged);
    if !gate.live(stop) {
        return Ok(cancelled());
    }
    // Reject any change since the initial read, including edits outside the snippet.
    // A concurrent writer can still race after this recheck and before rename (not CAS).
    let current_metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.file_type().is_file() => metadata,
        Ok(_) => return Ok(stale("stale_target", "target type changed before save")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(stale("stale_target", "target disappeared before save"));
        }
        Err(error) => return Ok(io_error(error)),
    };
    if current_metadata.permissions().mode() != metadata.permissions().mode() {
        return Ok(stale(
            "stale_target",
            "target permissions changed before save",
        ));
    }
    if current_metadata.len() > MAX_EDIT_FILE_BYTES {
        return Ok(NativeToolResult::Error(NativeToolError::Limit));
    }
    let current = match read_bounded_file(&target, MAX_EDIT_FILE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(NativeToolResult::Error(NativeToolError::Limit)),
        Err(error) => return Ok(io_error(error)),
    };
    if current != before || stop.is_requested() {
        return Ok(if stop.is_requested() {
            cancelled()
        } else {
            stale(
                "stale_target",
                "target changed before save; no replacement was published",
            )
        });
    }
    if let Err(error) = fs::rename(&temp.path, &target) {
        return Ok(io_error(error));
    }
    temp.disarm();
    let directory_synced = sync_directory(parent).is_ok();
    Ok(output_result(json!({
        "ok": true,
        "effect_applied": true,
        "path": args.path,
        "bytes_written": replacement.len(),
        "replacements": 1,
        "stale_check": "exact before-state rechecked immediately before rename; not strict CAS",
        "directory_sync": if directory_synced {"confirmed"} else {"not_confirmed"},
    }))
    .unwrap_or(NativeToolResult::Error(NativeToolError::Limit)))
}

struct TempPath {
    path: PathBuf,
    armed: bool,
}
impl TempPath {
    fn disarm(mut self) {
        self.armed = false;
    }
}
impl Drop for TempPath {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_temp(parent: &Path) -> std::io::Result<(File, TempPath)> {
    for _ in 0..32 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let name = format!(".demi-native-{}-{sequence}.tmp", std::process::id());
        let path = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((file, TempPath { path, armed: true })),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate temporary file",
    ))
}

fn sync_directory(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

fn open_nonblocking(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> std::io::Result<Option<Vec<u8>>> {
    // O_NONBLOCK ensures a path replaced with a FIFO between a path-level check and
    // open cannot park this worker. Validate the opened descriptor before reading.
    let file = open_nonblocking(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > max_bytes {
        return Ok(None);
    }
    let capacity = usize::try_from(metadata.len()).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        Ok(None)
    } else {
        Ok(Some(bytes))
    }
}

fn output_result(value: Value) -> Option<NativeToolResult> {
    let output = serde_json::to_string(&value).ok()?;
    (output.len() <= MAX_RESULT_BYTES).then_some(NativeToolResult::Output(output))
}

fn cancelled() -> NativeToolResult {
    NativeToolResult::Error(NativeToolError::Cancelled)
}

fn stale(code: &str, message: &str) -> NativeToolResult {
    output_result(
        json!({"ok": false, "effect_applied": false, "error": {"code": code, "message": message}}),
    )
    .unwrap_or(NativeToolResult::Error(NativeToolError::Limit))
}

fn io_error(error: std::io::Error) -> NativeToolResult {
    let kind = if error.kind() == std::io::ErrorKind::PermissionDenied {
        NativeToolError::Permission
    } else {
        NativeToolError::Io
    };
    NativeToolResult::Error(kind)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = *chunk.get(1).unwrap_or(&0);
        let c = *chunk.get(2).unwrap_or(&0);
        output.push(TABLE[(a >> 2) as usize] as char);
        output.push(TABLE[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
        output.push(if chunk.len() > 1 {
            TABLE[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            TABLE[(c & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    output
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, group) in bytes.chunks_exact(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let a = value(group[0])?;
        let b = value(group[1])?;
        let pad_c = group[2] == b'=';
        let pad_d = group[3] == b'=';
        if (!last && pad_d) || (pad_c && !pad_d) {
            return None;
        }
        let c = if pad_c { 0 } else { value(group[2])? };
        let d = if pad_d { 0 } else { value(group[3])? };
        if (pad_c && b & 0x0f != 0) || (pad_d && !pad_c && c & 0x03 != 0) {
            return None;
        }
        output.push((a << 2) | (b >> 4));
        if !pad_c {
            output.push((b << 4) | (c >> 2));
        }
        if !pad_d {
            output.push((c << 6) | d);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use demi_core::{native_policy::NativeRole, provider::ToolDefinition};
    use std::{env, os::unix::fs::PermissionsExt, sync::atomic::AtomicUsize};

    static TEMP_ID: AtomicUsize = AtomicUsize::new(1);
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            for _ in 0..32 {
                let path = env::temp_dir().join(format!(
                    "demi-native-files-test-{}-{}",
                    std::process::id(),
                    TEMP_ID.fetch_add(1, Ordering::Relaxed),
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create disposable test directory: {error}"),
                }
            }
            panic!("could not allocate disposable test directory");
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn adapter_output(cwd: &Path, name: &str, arguments: Value) -> Value {
        // Exercise the same argument parser and dispatcher used by NativeFileHost for
        // every generated cursor, rather than bypassing validation in a helper call.
        let call = ProposedToolCall {
            id: "cursor-regression".into(),
            name: name.into(),
            arguments_json: arguments.to_string(),
        };
        let request = parse_request(&call).expect("adapter accepts generated cursor");
        let NativeToolResult::Output(output) =
            execute_request(cwd, request, &NativeStop::default(), &FileGate::local()).unwrap()
        else {
            panic!("adapter cursor request returns JSON output");
        };
        serde_json::from_str(&output).unwrap()
    }

    fn create_control_named_search_fixtures(cwd: &Path) -> Vec<String> {
        let names = vec!["a\n".to_owned(), "m\t".to_owned(), "z\u{0001}".to_owned()];
        for name in &names {
            fs::write(cwd.join(name), "needle\n").unwrap();
        }
        names
    }

    #[test]
    fn tools_have_inspect_work_split_and_core_schema_sizes() {
        let tools = tool_definitions();
        assert_eq!(tools.len(), 5);
        for tool in &tools {
            assert!(tool.definition.parameters_json.len() <= 4096);
        }
        assert!(
            tools
                .iter()
                .filter(|tool| tool.access == NativeAccess::Inspect)
                .all(|tool| NativeRole::Emissary.allows(tool.access))
        );
        assert!(
            tools
                .iter()
                .filter(|tool| tool.access == NativeAccess::Work)
                .all(|tool| !NativeRole::Emissary.allows(tool.access))
        );
        let _: Vec<ToolDefinition> = tools.into_iter().map(|tool| tool.definition).collect();
    }

    #[tokio::test]
    async fn dropping_host_worker_closes_pending_gate_and_joins_thread() {
        let (request_tx, boundary_rx) = mpsc::unbounded_channel();
        let gate = FileGate::runtime(request_tx, Handle::current());
        let stop = NativeStop::default();
        let completed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_completed = std::sync::Arc::clone(&completed);
        let (result_tx, result_rx) = std_mpsc::sync_channel(1);
        let join = thread::spawn(move || {
            let live = gate.live(&stop);
            worker_completed.store(true, Ordering::Release);
            let _ = result_tx.send(Ok(if live {
                NativeToolResult::Output("unexpected live dispatch".into())
            } else {
                cancelled()
            }));
        });
        let worker = JoinedFileWorker {
            join: Some(join),
            boundary_rx,
            result_rx,
        };
        tokio::task::yield_now().await;
        drop(worker);
        assert!(completed.load(Ordering::Acquire));
    }

    #[test]
    fn filesystem_permission_denial_is_reported_when_os_enforces_it() {
        let temp = Scratch::new();
        let cwd = temp.path().to_path_buf();
        let locked = cwd.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("private.txt"), "private fixture").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
        let result = read_file(
            &cwd,
            ReadArguments {
                path: "locked/private.txt".into(),
                offset: 0,
                max_bytes: 128,
            },
            &NativeStop::default(),
        )
        .unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        match result {
            NativeToolResult::Error(NativeToolError::Permission) => {}
            NativeToolResult::Output(_) => {
                // Privileged test users may bypass discretionary mode bits; the fixed
                // mapping itself is tested independently below.
            }
            other => panic!("unexpected permission result: {other:?}"),
        }
    }

    #[test]
    fn permission_failures_map_to_fixed_permission_error() {
        let result = io_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(matches!(
            result,
            NativeToolResult::Error(NativeToolError::Permission)
        ));
    }

    #[test]
    fn base64_round_trips_binary_and_rejects_noncanonical_padding() {
        for bytes in [b"".as_slice(), b"a", b"ab", b"abc", &[0, 255, 1, 128]] {
            let encoded = base64_encode(bytes);
            assert_eq!(base64_decode(&encoded).unwrap(), bytes);
        }
        assert!(base64_decode("AB==").is_none());
        assert!(base64_decode("A===").is_none());
        assert!(base64_decode("YWJ=").is_none());
    }

    #[test]
    fn stale_edit_rechecks_whole_before_state_and_preserves_empty_files() {
        let temp = Scratch::new();
        let cwd = temp.path().to_path_buf();
        fs::write(cwd.join("file.txt"), "expected text and tail").unwrap();
        let output = edit_file(
            &cwd,
            EditArguments {
                path: "file.txt".into(),
                expected: "missing".into(),
                expected_file: None,
                replacement: "new".into(),
            },
            &NativeStop::default(),
            &FileGate::local(),
        )
        .unwrap();
        let NativeToolResult::Output(output) = output else {
            panic!("stale result should be explicit")
        };
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap()["error"]["code"],
            "stale_target"
        );
        assert_eq!(
            fs::read_to_string(cwd.join("file.txt")).unwrap(),
            "expected text and tail"
        );

        fs::write(cwd.join("empty.txt"), []).unwrap();
        let output = edit_file(
            &cwd,
            EditArguments {
                path: "empty.txt".into(),
                expected: String::new(),
                expected_file: Some(String::new()),
                replacement: "created through empty-file edit".into(),
            },
            &NativeStop::default(),
            &FileGate::local(),
        )
        .unwrap();
        assert!(matches!(output, NativeToolResult::Output(_)));
        assert_eq!(
            fs::read_to_string(cwd.join("empty.txt")).unwrap(),
            "created through empty-file edit"
        );
    }

    #[test]
    fn create_failure_is_reported_without_claiming_success_or_leaving_stage_files() {
        let temp = Scratch::new();
        let cwd = temp.path().to_path_buf();
        fs::write(cwd.join("not-a-directory"), "x").unwrap();
        let refused = write_file(
            &cwd,
            WriteArguments {
                path: "not-a-directory".into(),
                content: "must not replace".into(),
                encoding: "utf8".into(),
            },
            &NativeStop::default(),
            &FileGate::local(),
        )
        .unwrap();
        let NativeToolResult::Output(refused) = refused else {
            panic!("existing target refusal should be explicit")
        };
        assert_eq!(
            serde_json::from_str::<Value>(&refused).unwrap()["error"]["code"],
            "already_exists"
        );
        assert_eq!(
            fs::read_to_string(cwd.join("not-a-directory")).unwrap(),
            "x"
        );
        let result = write_file(
            &cwd,
            WriteArguments {
                path: "not-a-directory/child".into(),
                content: "must not be written".into(),
                encoding: "utf8".into(),
            },
            &NativeStop::default(),
            &FileGate::local(),
        )
        .unwrap();
        assert!(matches!(
            result,
            NativeToolResult::Error(NativeToolError::Io)
        ));
        assert!(fs::read_dir(&cwd).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".demi-native-")
        }));
    }

    #[test]
    fn list_and_search_results_are_bounded_and_return_continuation_cursors() {
        let temp = Scratch::new();
        let cwd = temp.path().to_path_buf();
        let long_name = "n".repeat(240);
        for index in 0..100 {
            fs::write(cwd.join(format!("{index:03}-{long_name}")), "needle\n").unwrap();
        }
        let listed = list_files(
            &cwd,
            ListArguments {
                path: ".".into(),
                after: None,
                max_entries: 100,
            },
            &NativeStop::default(),
        )
        .unwrap();
        let NativeToolResult::Output(listed) = listed else {
            panic!("bounded list result")
        };
        assert!(listed.len() <= MAX_OUTPUT_BYTES);
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["has_more"], true);
        let after = listed["next_after"].as_str().unwrap().to_owned();

        let searched = search_text(
            &cwd,
            SearchArguments {
                path: ".".into(),
                query: "needle".into(),
                max_depth: 0,
                max_hits: 100,
                max_files: 256,
                after_path: None,
                after_line: None,
            },
            &NativeStop::default(),
        )
        .unwrap();
        let NativeToolResult::Output(searched) = searched else {
            panic!("bounded search result")
        };
        assert!(searched.len() <= MAX_OUTPUT_BYTES);
        let searched: Value = serde_json::from_str(&searched).unwrap();
        assert_eq!(searched["has_more"], true);
        let cursor = searched["next_after"].clone();
        let next_page = search_text(
            &cwd,
            SearchArguments {
                path: ".".into(),
                query: "needle".into(),
                max_depth: 0,
                max_hits: 100,
                max_files: 256,
                after_path: Some(cursor["path"].as_str().unwrap().to_owned()),
                after_line: Some(cursor["line"].as_u64().unwrap() as usize),
            },
            &NativeStop::default(),
        )
        .unwrap();
        let NativeToolResult::Output(next_page) = next_page else {
            panic!("bounded search continuation")
        };
        let next_page: Value = serde_json::from_str(&next_page).unwrap();
        assert!(
            next_page["hits"][0]["path"].as_str().unwrap() > cursor["path"].as_str().unwrap()
                || next_page["hits"][0]["line"].as_u64().unwrap()
                    > cursor["line"].as_u64().unwrap()
        );
        assert!(after.len() <= 255);
    }

    #[test]
    fn list_pages_round_trip_control_character_filename_cursors_through_adapter_parser() {
        let temp = Scratch::new();
        let cwd = temp.path();
        let expected = create_control_named_search_fixtures(cwd);
        let mut after: Option<String> = None;
        let mut observed = Vec::new();

        loop {
            let mut arguments = json!({"path": ".", "max_entries": 1});
            if let Some(cursor) = &after {
                arguments["after"] = json!(cursor);
            }
            let page = adapter_output(cwd, "list_files", arguments);
            let entries = page["entries"].as_array().unwrap();
            assert_eq!(entries.len(), 1);
            let name = entries[0]["name"].as_str().unwrap().to_owned();
            if let Some(previous) = observed.last() {
                assert!(name > *previous, "list cursor must make strict progress");
            }
            observed.push(name);
            if !page["has_more"].as_bool().unwrap() {
                assert!(page["next_after"].is_null());
                break;
            }
            let cursor = page["next_after"].as_str().unwrap().to_owned();
            assert_eq!(Some(cursor.clone()), observed.last().cloned());
            after = Some(cursor);
        }

        assert_eq!(observed, expected);
    }

    #[test]
    fn search_pages_round_trip_control_character_filename_cursors_through_adapter_parser() {
        let temp = Scratch::new();
        let cwd = temp.path();
        let expected = create_control_named_search_fixtures(cwd);
        let mut after: Option<(String, usize)> = None;
        let mut observed = Vec::new();

        loop {
            let mut arguments = json!({
                "path": ".",
                "query": "needle",
                "max_depth": 0,
                "max_hits": 1,
                "max_files": 10,
            });
            if let Some((path, line)) = &after {
                arguments["after_path"] = json!(path);
                arguments["after_line"] = json!(line);
            }
            let page = adapter_output(cwd, "search_text", arguments);
            let hits = page["hits"].as_array().unwrap();
            assert_eq!(hits.len(), 1);
            let cursor = (
                hits[0]["path"].as_str().unwrap().to_owned(),
                hits[0]["line"].as_u64().unwrap() as usize,
            );
            if let Some(previous) = &after {
                assert!(
                    cursor > *previous,
                    "search cursor must make strict progress"
                );
            }
            observed.push(cursor.clone());
            assert_eq!(page["next_after"]["path"], cursor.0);
            assert_eq!(page["next_after"]["line"], cursor.1);
            if !page["has_more"].as_bool().unwrap() {
                break;
            }
            after = Some(cursor);
        }

        assert_eq!(
            observed,
            expected
                .into_iter()
                .map(|path| (path, 1))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn listing_rejects_non_directory_and_search_reports_binary_and_large_skip_rules() {
        let temp = Scratch::new();
        let cwd = temp.path().to_path_buf();
        fs::write(cwd.join("not-dir"), "x").unwrap();
        let list = list_files(
            &cwd,
            ListArguments {
                path: "not-dir".into(),
                after: None,
                max_entries: 50,
            },
            &NativeStop::default(),
        )
        .unwrap();
        assert!(matches!(list, NativeToolResult::Error(NativeToolError::Io)));
        fs::write(cwd.join("binary"), [0xff, 0x00]).unwrap();
        fs::write(
            cwd.join("large"),
            vec![b'x'; MAX_SEARCH_FILE_BYTES as usize + 1],
        )
        .unwrap();
        let result = search_text(
            &cwd,
            SearchArguments {
                path: ".".into(),
                query: "x".into(),
                max_depth: 0,
                max_hits: 5,
                max_files: 20,
                after_path: None,
                after_line: None,
            },
            &NativeStop::default(),
        )
        .unwrap();
        let NativeToolResult::Output(json) = result else {
            panic!("search should produce a bounded response")
        };
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["skipped_binary_files"], 1);
        assert_eq!(value["skipped_files_over_2_mib"], 1);
    }

    #[test]
    fn fifo_read_is_nonblocking_and_dropping_host_work_joins_without_a_writer() {
        const HELPER: &str = "DEMI_NATIVE_FIFO_TEST_HELPER";
        if env::var_os(HELPER).as_deref() == Some(std::ffi::OsStr::new("child")) {
            use std::os::unix::ffi::OsStrExt;

            let temp = Scratch::new();
            let cwd = temp.path();
            let fifo = cwd.join("readerless-fifo");
            let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
            // SAFETY: c_path is a live NUL-terminated path; this creates a disposable FIFO.
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

            let stop = NativeStop::default();
            let gate = FileGate::local();
            let (boundary_tx, boundary_rx) = mpsc::unbounded_channel();
            drop(boundary_tx);
            let (result_tx, result_rx) = std_mpsc::sync_channel(1);
            let (observed_tx, observed_rx) = std_mpsc::sync_channel(1);
            let worker_cwd = cwd.to_path_buf();
            let worker_fifo = fifo.clone();
            let join = thread::spawn(move || {
                let result = execute_request(
                    &worker_cwd,
                    Request::Read(ReadArguments {
                        path: worker_fifo.to_string_lossy().into_owned(),
                        offset: 0,
                        max_bytes: 32,
                    }),
                    &stop,
                    &gate,
                )
                .unwrap();
                let _ = observed_tx.send(result.clone());
                let _ = result_tx.send(Ok(result));
            });
            let worker = JoinedFileWorker {
                join: Some(join),
                boundary_rx,
                result_rx,
            };
            thread::sleep(Duration::from_millis(100));
            let drop_started = std::time::Instant::now();
            drop(worker);
            assert!(drop_started.elapsed() < Duration::from_secs(1));
            assert!(matches!(
                observed_rx.try_recv(),
                Ok(NativeToolResult::Error(NativeToolError::Denied))
            ));

            assert!(matches!(
                read_file(
                    cwd,
                    ReadArguments {
                        path: fifo.to_string_lossy().into_owned(),
                        offset: 0,
                        max_bytes: 32,
                    },
                    &NativeStop::default(),
                )
                .unwrap(),
                NativeToolResult::Error(NativeToolError::Denied)
            ));
            assert!(
                read_bounded_file(&fifo, MAX_SEARCH_FILE_BYTES)
                    .unwrap()
                    .is_none()
            );
            assert!(matches!(
                search_one_file(
                    &fifo,
                    "fifo",
                    "needle",
                    None,
                    &mut Vec::new(),
                    5,
                    &NativeStop::default()
                ),
                Ok(FileSearch::Large)
            ));
            assert!(matches!(
                edit_file(
                    cwd,
                    EditArguments {
                        path: fifo.to_string_lossy().into_owned(),
                        expected: "needle".into(),
                        expected_file: None,
                        replacement: "replacement".into(),
                    },
                    &NativeStop::default(),
                    &FileGate::local(),
                )
                .unwrap(),
                NativeToolResult::Error(NativeToolError::Denied)
            ));
            return;
        }

        let mut child = std::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "native_files::tests::fifo_read_is_nonblocking_and_dropping_host_work_joins_without_a_writer",
                "--nocapture",
            ])
            .env_clear()
            .env(HELPER, "child")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "readerless FIFO blocked the helper until its bounded kill: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            thread::sleep(Duration::from_millis(10));
        };
        let output = child.wait_with_output().unwrap();
        assert!(
            status.success(),
            "FIFO helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn edit_rejects_permission_change_after_staging_before_publication() {
        let temp = Scratch::new();
        let cwd = temp.path().to_path_buf();
        let target = cwd.join("permissions.txt");
        fs::write(&target, "unchanged contents").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        let (boundary_tx, mut boundary_rx) = mpsc::unbounded_channel();
        let gate = FileGate::runtime(boundary_tx, Handle::current());
        let worker_target = target.clone();
        let join = thread::spawn(move || {
            edit_file(
                &cwd,
                EditArguments {
                    path: worker_target.to_string_lossy().into_owned(),
                    expected: "unchanged".into(),
                    expected_file: None,
                    replacement: "modified".into(),
                },
                &NativeStop::default(),
                &gate,
            )
        });

        let reply = tokio::time::timeout(Duration::from_secs(5), boundary_rx.recv())
            .await
            .expect("edit reached staged publication boundary")
            .expect("edit boundary request remains connected");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        reply.send(true).unwrap();
        let result = tokio::task::spawn_blocking(move || join.join().unwrap())
            .await
            .unwrap()
            .unwrap();

        let NativeToolResult::Output(output) = result else {
            panic!("permission staleness should be an explicit edit result")
        };
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap()["error"]["code"],
            "stale_target"
        );
        assert_eq!(fs::read(&target).unwrap(), b"unchanged contents");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
