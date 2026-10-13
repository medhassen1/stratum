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
    /// Every input table: the upper-level ones first, then the overlaps.
    /// This is the precedence order for merging (earlier wins).
    pub fn all_tables(&self) -> impl Iterator<Item = &TableMeta> {
        self.inputs.iter().chain(self.overlaps.iter())
    }

    /// Numbers of every table the task will delete once it succeeds.
    pub fn obsolete_numbers(&self) -> Vec<u64> {
        self.all_tables().map(|t| t.number).collect()
    }

    /// Smallest and largest key touched by the task.
    pub fn key_range(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        let lo = self.all_tables().map(|t| &t.smallest).min()?.clone();
        let hi = self.all_tables().map(|t| &t.largest).max()?.clone();
        Some((lo, hi))
    }

    // @@TASK_IMPL
}

fn overlapping(manifest: &Manifest, level: u32, lo: &[u8], hi: &[u8]) -> Vec<TableMeta> {
    manifest.level_tables(level).into_iter().filter(|t| t.overlaps(lo, hi)).cloned().collect()
}

/// Compact all of level 0 into level 1 if it has grown past its trigger.
fn pick_level0(manifest: &Manifest, options: &Options) -> Option<Task> {
    if options.l0_compaction_trigger == 0 {
        return None;
    }
    let inputs: Vec<TableMeta> = manifest.level_tables(0).into_iter().cloned().collect();
    if inputs.len() < options.l0_compaction_trigger {
        return None;
    }
    let lo = inputs.iter().map(|t| &t.smallest).min()?.clone();
    let hi = inputs.iter().map(|t| &t.largest).max()?.clone();
    let overlaps = overlapping(manifest, 1, &lo, &hi);
    Some(Task { level: 0, output_level: 1, inputs, overlaps })
}

/// Push one table down from the first level that exceeds its size budget.
fn pick_oversized_level(manifest: &Manifest, options: &Options) -> Option<Task> {
    for level in 1..options.max_levels.saturating_sub(1) {
        if manifest.level_bytes(level) <= options.level_limit_bytes(level) {
            continue;
        }
        // The widest table frees the most space; ties go to the lowest key.
        let victim = manifest
            .level_tables(level)
            .into_iter()
            .max_by(|a, b| a.file_size.cmp(&b.file_size).then_with(|| b.smallest.cmp(&a.smallest)))?
            .clone();
        let overlaps = overlapping(manifest, level + 1, &victim.smallest, &victim.largest);
        return Some(Task { level, output_level: level + 1, inputs: vec![victim], overlaps });
    }
    None
}

/// Choose the next compaction, if any is warranted.
pub fn pick(manifest: &Manifest, options: &Options) -> Option<Task> {
    pick_level0(manifest, options).or_else(|| pick_oversized_level(manifest, options))
}

/// A task that merges every live table into the bottom level.
pub fn pick_full(manifest: &Manifest, options: &Options) -> Option<Task> {
    if manifest.tables.is_empty() {
        return None;
    }
    let bottom = options.max_levels - 1;
    let mut inputs: Vec<TableMeta> = Vec::new();
    for level in 0..bottom {
        inputs.extend(manifest.level_tables(level).into_iter().cloned());
    }
    let overlaps: Vec<TableMeta> = manifest.level_tables(bottom).into_iter().cloned().collect();
    Some(Task { level: 0, output_level: bottom, inputs, overlaps })
}

/// True when no table deeper than `output_level` could hold older versions of
/// keys in `[lo, hi]`, so tombstones in that range may be dropped.
pub fn is_bottommost(manifest: &Manifest, output_level: u32, lo: &[u8], hi: &[u8]) -> bool {
    manifest.tables.iter().all(|t| t.level <= output_level || !t.overlaps(lo, hi))
}

// @@PLANNER

#[cfg(test)]
mod tests {
    use super::*;

    // @@COMPACTION_TESTS
}
