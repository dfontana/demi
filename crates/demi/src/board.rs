//! Read-only board CLI; bound clients retain their normal board scope.
use crate::{Client, commands::resolve};
use clap::{ArgGroup, Args};
use demi_daemon::util::Result;
use demi_protocol::board::{
    BoardPage, BoardThreadPage, BoardThreadParams, BoardThreadsParams, RepoBoard, RepoBoardId,
    RepoThreadParams, RepoThreadSummary, RepoThreadsParams, ThreadId,
};
use demi_protocol::daemon::{Empty, method};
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
    if repo {
        return read_repo(c, selector.map(RepoBoardId), thread_id, after, limit);
    }

    let selector = selector.ok_or("select an agent board or use --repo")?;
    let parent_id = resolve(c, &selector)?.id;
    if let Some(thread_id) = thread_id {
        print_json(&c.boards_thread(BoardThreadParams {
            parent_id,
            thread_id,
            after,
            limit,
        })?)
    } else {
        print_json(&c.boards_threads(BoardThreadsParams {
            parent_id,
            after,
            limit,
        })?)
    }
}

fn read_repo(
    c: &mut Client,
    repo_id: Option<RepoBoardId>,
    thread_id: Option<ThreadId>,
    after: Option<String>,
    limit: Option<u32>,
) -> Result<()> {
    let Some(repo_id) = repo_id else {
        let boards: Vec<RepoBoard> = c.request(
            method::BOARDS_REPOS,
            &Empty::default(),
            "decode repository boards",
        )?;
        return print_json(&boards);
    };
    if let Some(thread_id) = thread_id {
        let page: BoardThreadPage<RepoThreadSummary> = c.request(
            method::BOARDS_REPO_THREAD,
            &RepoThreadParams {
                repo_id,
                thread_id,
                after,
                limit,
            },
            "decode repository thread",
        )?;
        print_json(&page)
    } else {
        let page: BoardPage<RepoThreadSummary> = c.request(
            method::BOARDS_REPO_THREADS,
            &RepoThreadsParams {
                repo_id,
                after,
                limit,
            },
            "decode repository threads",
        )?;
        print_json(&page)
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
