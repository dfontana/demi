//! An index over one snapshot's raw agent IDs and parent edges.

use std::collections::{HashMap, HashSet};

use crate::ids::AgentId;

/// Positions refer to the input row order, not depth or creation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    Missing,
    Unique(usize),
    Ambiguous { last: usize },
}

impl Registration {
    pub fn last(self) -> Option<usize> {
        match self {
            Self::Missing => None,
            Self::Unique(index) | Self::Ambiguous { last: index } => Some(index),
        }
    }

    pub fn unique(self) -> Option<usize> {
        match self {
            Self::Unique(index) => Some(index),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct AgentForest<'a> {
    edges: Vec<(&'a AgentId, Option<&'a AgentId>)>,
    by_id: HashMap<&'a AgentId, Registration>,
    children: HashMap<&'a AgentId, Vec<usize>>,
}

impl<'a> AgentForest<'a> {
    pub fn new(edges: impl IntoIterator<Item = (&'a AgentId, Option<&'a AgentId>)>) -> Self {
        let mut forest = Self::default();
        for (id, parent) in edges {
            let index = forest.edges.len();
            forest.edges.push((id, parent));
            forest
                .by_id
                .entry(id)
                .and_modify(|row| *row = Registration::Ambiguous { last: index })
                .or_insert(Registration::Unique(index));
            if let Some(parent) = parent {
                forest.children.entry(parent).or_default().push(index);
            }
        }
        forest
    }

    pub fn lookup(&self, id: &AgentId) -> Registration {
        self.by_id.get(id).copied().unwrap_or(Registration::Missing)
    }

    /// Raw child rows in input order, including duplicates and children of absent parents.
    pub fn children(&self, id: &AgentId) -> impl Iterator<Item = usize> + '_ {
        self.children.get(id).into_iter().flatten().copied()
    }

    /// Walk from the starting ID toward a parentless row. Missing or duplicate
    /// registrations are visible; continuing through a duplicate uses its last row.
    /// A cycle is bounded by the row count and never reaches a parentless row.
    pub fn lineage(&self, id: &AgentId) -> impl Iterator<Item = Registration> + '_ {
        std::iter::successors(Some(self.lookup(id)), |row| {
            self.edges[row.last()?].1.map(|parent| self.lookup(parent))
        })
        .take(self.edges.len() + 1)
    }

    /// Follow raw child edges, visiting each ID once. Includes the starting ID,
    /// even if absent from the snapshot. Callers retain their own row ordering.
    pub fn reachable_ids<'root>(&self, root: &'root AgentId) -> HashSet<&'root AgentId>
    where
        'a: 'root,
    {
        let mut seen = HashSet::new();
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            if seen.insert(id) {
                pending.extend(self.children(id).map(|index| self.edges[index].0));
            }
        }
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_edges_keep_duplicates_missing_parents_and_cycles_distinct() {
        let [root, dup, leaf, orphan, missing, cycle] =
            ["root", "dup", "leaf", "orphan", "missing", "cycle"].map(AgentId::from);
        let forest = AgentForest::new([
            (&dup, Some(&root)),
            (&leaf, Some(&dup)),
            (&root, None),
            (&orphan, Some(&missing)),
            (&cycle, Some(&cycle)),
            (&dup, Some(&cycle)),
            (&dup, Some(&root)),
        ]);
        assert_eq!(forest.children(&root).collect::<Vec<_>>(), [0, 6]);
        assert_eq!(
            forest.lineage(&leaf).collect::<Vec<_>>(),
            [
                Registration::Unique(1),
                Registration::Ambiguous { last: 6 },
                Registration::Unique(2)
            ],
        );
        assert_eq!(
            forest.lineage(&orphan).collect::<Vec<_>>(),
            [Registration::Unique(3), Registration::Missing],
        );
        assert!(
            forest
                .lineage(&cycle)
                .all(|row| row == Registration::Unique(4))
        );
        assert_eq!(
            forest.reachable_ids(&cycle),
            HashSet::from([&cycle, &dup, &leaf])
        );
        assert_eq!(
            forest.reachable_ids(&missing),
            HashSet::from([&missing, &orphan])
        );
    }
}
