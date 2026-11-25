//! Owner read surface; bound clients retain their normal board scope.
use crate::Client;
use clap::Args;
use demi_daemon::util::Result;
use demi_protocol::board::{
    BoardPage, BoardThreadPage, RepoBoard, RepoBoardId, RepoThreadParams, RepoThreadSummary,
    RepoThreadsParams, ThreadId,
};
use demi_protocol::daemon::{Empty, method};
use serde::Serialize;

#[derive(Args)]
pub(super) struct ReadBoard {
    /// Opaque repoId returned by `demi repo-board`.
    repo_id: Option<String>,
    /// Thread ID from this board.
    #[arg(requires = "repo_id")]
    thread_id: Option<String>,
    /// Opaque continuation cursor from the previous page.
    #[arg(long, requires = "repo_id")]
    after: Option<String>,
    #[arg(long,requires="repo_id",value_parser=clap::value_parser!(u32).range(1..=50))]
    limit: Option<u32>,
}

pub(super) fn read(c: &mut Client, args: ReadBoard) -> Result<()> {
    let Some(repo_id) = args.repo_id.map(RepoBoardId) else {
        let boards: Vec<RepoBoard> = c.request(
            method::BOARDS_REPOS,
            &Empty::default(),
            "decode repository boards",
        )?;
        return print_json(&boards);
    };
    let (after, limit) = (args.after, args.limit);
    if let Some(thread_id) = args.thread_id.map(ThreadId) {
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
