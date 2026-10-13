//! Deciding what to compact.
//!
//! The tree has `Options::max_levels` levels. Level 0 holds freshly flushed
//! tables whose key ranges may overlap each other. Every deeper level is one
//! sorted run: its tables cover disjoint, increasing key ranges. A compaction
//! merges some tables from level `n` with every overlapping table in level
//! `n + 1` and writes the result into level `n + 1`.
//!
//! This module only *plans*: it looks at a [`Manifest`] and the options and
//! returns a [`Task`]. Running the task lives in `db.rs` because it needs
//! file access.

use crate::manifest::{Manifest, TableMeta};
use crate::options::Options;

/// A unit of compaction work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// Level the inputs come from.
    pub level: u32,
    /// Level the merged output is written to.
    pub output_level: u32,
    /// Tables from `level`, newest first.
    pub inputs: Vec<TableMeta>,
    /// Overlapping tables from `output_level`.
    pub overlaps: Vec<TableMeta>,
}

impl Task {
    // @@TASK_IMPL
}

// @@PLANNER

#[cfg(test)]
mod tests {
    use super::*;

    // @@COMPACTION_TESTS
}
