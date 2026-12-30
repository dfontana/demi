//! Presentation only. Names and tags never select a recipient.

use super::{App, board::safe_inline};
use demi_protocol::{agent::AgentRow, ids::AgentId};
use std::collections::{HashMap, HashSet};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const DIGITS: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const SHORT_BITS: u32 = 25;

#[derive(Default)]
pub(super) struct AgentTags {
    by_id: HashMap<AgentId, String>,
    used: HashSet<String>,
}

impl AgentTags {
    /// Reserve tags for the lifetime of this TUI. Adding, renaming, moving or
    /// removing a row cannot change the tag on an existing draft. IDs are the
    /// only identity that travels across sessions or goes into actions.
    pub(super) fn observe(&mut self, rows: &[AgentRow]) {
        let mut new: Vec<_> = rows
            .iter()
            .map(|row| &row.id)
            .filter(|id| !self.by_id.contains_key(*id))
            .collect();
        new.sort_unstable();
        new.dedup();
        for id in new {
            let seed = id.0.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            });
            let mut probe = 0_u64;
            loop {
                // Grow the tag rather than wrapping if the short space fills.
                let bits = (seed.wrapping_add(probe) & ((1 << SHORT_BITS) - 1))
                    + (probe >> SHORT_BITS) * (1 << SHORT_BITS);
                let mut value = bits;
                let mut digits = Vec::new();
                loop {
                    digits.push(DIGITS[(value & 31) as usize]);
                    value >>= 5;
                    if value == 0 && digits.len() >= (SHORT_BITS / 5) as usize {
                        break;
                    }
                }
                let tag = format!(
                    "#{}",
                    digits.into_iter().rev().map(char::from).collect::<String>()
                );
                if self.used.insert(tag.clone()) {
                    self.by_id.insert(id.clone(), tag);
                    break;
                }
                probe += 1;
            }
        }
    }

    pub(super) fn get(&self, id: &AgentId) -> Option<&str> {
        self.by_id.get(id).map(String::as_str)
    }

    pub(super) fn label(&self, agent: &AgentRow, rows: &[AgentRow], width: usize) -> String {
        let name = safe_inline(&agent.name);
        if name.is_empty() {
            return self.get(&agent.id).unwrap_or("—").to_owned();
        }
        let duplicate = rows
            .iter()
            .any(|row| row.id != agent.id && safe_inline(&row.name) == name);
        if name.width() <= width && !duplicate {
            return name;
        }
        let Some(tag) = self.get(&agent.id).filter(|tag| tag.width() <= width) else {
            return shorten_name(&name, width);
        };
        let room = width.saturating_sub(tag.width() + 1);
        if room == 0 {
            return tag.to_owned();
        }
        let closest = rows
            .iter()
            .filter(|row| row.id != agent.id)
            .map(|row| safe_inline(&row.name))
            .filter(|other| other != &name)
            .map(|other| common_ends(&name, &other))
            .filter(|&(head, tail)| head > 0 && tail > 0)
            .max_by_key(|&(head, tail)| (head + tail, head));
        let label = closest.map_or_else(
            || shorten_name(&name, room),
            |(head, tail)| keep_middle(&name, room, head, tail),
        );
        format!("{label} {tag}")
    }
}

/// Keep a distinguishing segment when the normal tail clip would make two
/// completion rows read identically.
pub(super) fn distinguish(name: &str, other: &str, width: usize) -> String {
    let (head, tail) = common_ends(name, other);
    keep_middle(name, width, head, tail)
}

fn common_ends(left: &str, right: &str) -> (usize, usize) {
    let head = left
        .graphemes(true)
        .zip(right.graphemes(true))
        .take_while(|(a, b)| a == b)
        .count();
    let tail = left
        .graphemes(true)
        .rev()
        .zip(right.graphemes(true).rev())
        .take_while(|(a, b)| a == b)
        .count();
    let length = left
        .graphemes(true)
        .count()
        .min(right.graphemes(true).count());
    (head, tail.min(length.saturating_sub(head)))
}

fn take(parts: impl Iterator<Item = impl AsRef<str>>, width: usize) -> String {
    let mut s = String::new();
    let mut used = 0;
    for part in parts {
        let part = part.as_ref();
        used += part.width();
        if used > width {
            break;
        }
        s.push_str(part);
    }
    s
}

fn keep_middle(name: &str, width: usize, head: usize, tail: usize) -> String {
    let parts: Vec<_> = name.graphemes(true).collect();
    if width < 8 || head + tail >= parts.len() || name.width() <= width {
        return shorten_name(name, width);
    }
    // Preserve the different segment first. Extend it up to nearby word
    // boundaries so `east` and `west` don't become a single changed letter.
    let boundary = |part: &&str| ["-", "_", "/", " "].contains(part);
    let start = parts[..head]
        .iter()
        .rposition(boundary)
        .map_or(0, |i| i + 1);
    let end = parts[parts.len() - tail..]
        .iter()
        .position(boundary)
        .map_or(parts.len(), |i| i + parts.len() - tail);
    let (start, end) = if start == 0 || end == parts.len() {
        (head, parts.len() - tail)
    } else {
        (start, end)
    };
    let middle = take(parts[start..end].iter().copied(), (width - 2) / 2);
    if middle.is_empty() {
        return shorten_name(name, width);
    }
    let spare = width - middle.width() - 2;
    let first = take(parts[..start].iter().copied(), spare.div_ceil(2));
    let last = suffix(&parts[end..], spare - first.width());
    format!("{first}…{middle}…{last}")
}

fn suffix(parts: &[&str], width: usize) -> String {
    let mut used = 0;
    let count = parts
        .iter()
        .rev()
        .take_while(|part| {
            used += part.width();
            used <= width
        })
        .count();
    parts[parts.len() - count..].concat()
}

impl App {
    /// Shared visual label for compact chooser, request and chat addresses.
    /// Keep full names/IDs in proof and confirmation views.
    pub(super) fn agent_label(&self, id: &AgentId, width: usize) -> String {
        self.agents.iter().find(|row| &row.id == id).map_or_else(
            || shorten_name(&safe_inline(&id.0), width),
            |row| self.chat_header.tags.label(row, &self.agents, width),
        )
    }
}

pub(super) fn shorten_name(name: &str, width: usize) -> String {
    if name.width() <= width {
        return name.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let head = take(name.graphemes(true), (width - 1).div_ceil(2));
    let parts: Vec<_> = name[head.len()..].graphemes(true).collect();
    let tail = suffix(&parts, width - 1 - head.width());
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::row;

    #[test]
    fn tags_reserve_even_on_collision_and_survive_new_rows() {
        let a = row("a");
        let b = row("b");
        let mut tags = AgentTags::default();
        tags.observe(std::slice::from_ref(&a));
        let original = tags.get(&a.id).unwrap().to_owned();
        let mut other = AgentTags::default();
        other.observe(std::slice::from_ref(&b));
        let b_first = other.get(&b.id).unwrap().to_owned();
        tags.used.insert(b_first.clone());
        tags.observe(&[b.clone(), a.clone()]);
        assert_eq!(tags.get(&a.id), Some(original.as_str()));
        assert_ne!(tags.get(&b.id), Some(b_first.as_str()));
    }

    #[test]
    fn compact_names_preserve_middle_differences_and_graphemes() {
        let mut west = row("west");
        west.name = "atlas-csv-compatibility-west-migration-review".into();
        let mut east = row("east");
        east.name = "atlas-csv-compatibility-east-migration-review".into();
        let rows = [west, east];
        let mut tags = AgentTags::default();
        tags.observe(&rows);
        for (agent, region) in rows.iter().zip(["west", "east"]) {
            let label = tags.label(agent, &rows, 28);
            assert!(label.width() <= 28 && label.contains(region), "{label}");
            assert!(label.ends_with(tags.get(&agent.id).unwrap()));
        }
        assert_eq!(shorten_name("本次森林🗻", 5), "本…🗻");
        assert_eq!(shorten_name("abcdef", 1), "…");
    }
}
