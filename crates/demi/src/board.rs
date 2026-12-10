//! Read-only board CLI; bound clients retain their normal board scope.
use crate::{Client, commands::resolve};
use clap::{ArgGroup, Args};
use demi_daemon::util::Result;
use demi_protocol::board::{
    BoardThreadParams, BoardThreadsParams, RepoBoardId, RepoThreadParams, RepoThreadsParams,
    ThreadId,
};
use demi_tui::{BoardRead, BoardReadResult};
use serde::Serialize;

#[derive(Args)]
#[command(
    group(ArgGroup::new("board_mode").required(true).multiple(true).args(["selector", "repo"])),
    override_usage = "demi data board <AGENT> [THREAD_ID] [OPTIONS]\n       demi data board --repo [REPO_ID [THREAD_ID]] [OPTIONS]"
)]
pub(super) struct ReadBoard {
    /// Agent name or ID, or a repo ID from `demi data board --repo`.
    #[arg(value_name = "AGENT_OR_REPO_ID")]
    selector: Option<String>,
    /// Thread ID from the selected board.
    #[arg(requires = "selector")]
    thread_id: Option<String>,
    /// Read repository boards; omit the repo ID to list available boards.
    #[arg(long)]
    repo: bool,
    /// Opaque continuation cursor from the previous page of the selected board or thread.
    #[arg(long, requires = "selector")]
    after: Option<String>,
    /// Maximum threads or replies to return (1–50).
    #[arg(long, requires = "selector", value_parser = clap::value_parser!(u32).range(1..=50))]
    limit: Option<u32>,
}

pub(super) fn read(c: &mut Client, args: ReadBoard) -> Result<()> {
    let ReadBoard {
        selector,
        thread_id,
        repo,
        after,
        limit,
    } = args;
    let thread_id = thread_id.map(ThreadId);
    let request = if repo {
        match (selector.map(RepoBoardId), thread_id) {
            (None, _) => BoardRead::Repos,
            (Some(repo_id), None) => BoardRead::RepoThreads(RepoThreadsParams {
                repo_id,
                after,
                limit,
            }),
            (Some(repo_id), Some(thread_id)) => BoardRead::RepoThread(RepoThreadParams {
                repo_id,
                thread_id,
                after,
                limit,
            }),
        }
    } else {
        let selector = selector.ok_or("select an agent board or use --repo")?;
        let parent_id = resolve(c, &selector)?.id;
        match thread_id {
            None => BoardRead::Threads(BoardThreadsParams {
                parent_id,
                after,
                limit,
            }),
            Some(thread_id) => BoardRead::Thread(BoardThreadParams {
                parent_id,
                thread_id,
                after,
                limit,
            }),
        }
    };
    match c.board_read(request)? {
        BoardReadResult::Threads(page) => print_json(&page),
        BoardReadResult::Thread(page) => print_json(&page),
        BoardReadResult::Repos(boards) => print_json(&boards),
        BoardReadResult::RepoThreads(page) => print_json(&page),
        BoardReadResult::RepoThread(page) => print_json(&page),
    }
}

fn print_json(value: &impl Serialize) -> Result<()> {
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let mut safe = String::with_capacity(json.len());
    for ch in json.chars() {
        if matches!(ch, '\u{007f}'..='\u{009f}' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            use std::fmt::Write;
            write!(safe, "\\u{:04x}", ch as u32).expect("write String");
        } else {
            safe.push(ch);
        }
    }
    outln!("{safe}");
    Ok(())
}
