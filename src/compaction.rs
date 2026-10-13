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
    manifest
        .level_tables(level)
        .into_iter()
        .filter(|t| t.overlaps(lo, hi))
        .cloned()
        .collect()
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
    Some(Task {
        level: 0,
        output_level: 1,
        inputs,
        overlaps,
    })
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
            .max_by(|a, b| {
                a.file_size
                    .cmp(&b.file_size)
                    .then_with(|| b.smallest.cmp(&a.smallest))
            })?
            .clone();
        let overlaps = overlapping(manifest, level + 1, &victim.smallest, &victim.largest);
        return Some(Task {
            level,
            output_level: level + 1,
            inputs: vec![victim],
            overlaps,
        });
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
    Some(Task {
        level: 0,
        output_level: bottom,
        inputs,
        overlaps,
    })
}

/// True when no table deeper than `output_level` could hold older versions of
/// keys in `[lo, hi]`, so tombstones in that range may be dropped.
pub fn is_bottommost(manifest: &Manifest, output_level: u32, lo: &[u8], hi: &[u8]) -> bool {
    manifest
        .tables
        .iter()
        .all(|t| t.level <= output_level || !t.overlaps(lo, hi))
}

// @@PLANNER

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(number: u64, level: u32, lo: &str, hi: &str, size: u64) -> TableMeta {
        TableMeta {
            number,
            level,
            file_size: size,
            num_entries: 1,
            smallest: lo.as_bytes().to_vec(),
            largest: hi.as_bytes().to_vec(),
        }
    }

    fn manifest(tables: Vec<TableMeta>) -> Manifest {
        let next = tables.iter().map(|t| t.number).max().unwrap_or(0) + 1;
        Manifest {
            generation: 1,
            next_file_number: next,
            tables,
        }
    }

    fn opts() -> Options {
        Options::new()
            .l0_compaction_trigger(3)
            .level_base_bytes(1000)
            .max_levels(4)
    }

    fn numbers(ts: &[TableMeta]) -> Vec<u64> {
        ts.iter().map(|t| t.number).collect()
    }

    #[test]
    fn nothing_to_do_below_the_trigger() {
        let m = manifest(vec![meta(1, 0, "a", "z", 10), meta(2, 0, "a", "z", 10)]);
        assert_eq!(pick(&m, &opts()), None);
        assert_eq!(pick(&Manifest::new(), &opts()), None);
    }

    #[test]
    fn level0_trigger_takes_all_l0_newest_first_plus_overlaps() {
        let m = manifest(vec![
            meta(1, 0, "a", "f", 10),
            meta(2, 0, "d", "k", 10),
            meta(3, 0, "c", "e", 10),
            meta(4, 1, "a", "b", 50),
            meta(5, 1, "c", "h", 50),
            meta(6, 1, "m", "z", 50),
        ]);
        let task = pick(&m, &opts()).unwrap();
        assert_eq!((task.level, task.output_level), (0, 1));
        assert_eq!(numbers(&task.inputs), vec![3, 2, 1]);
        assert_eq!(numbers(&task.overlaps), vec![4, 5]);
        assert_eq!(task.obsolete_numbers(), vec![3, 2, 1, 4, 5]);
        assert_eq!(task.key_range(), Some((b"a".to_vec(), b"k".to_vec())));
    }

    #[test]
    fn disabled_trigger_never_picks_level0() {
        let m = manifest((1..=10).map(|n| meta(n, 0, "a", "z", 10)).collect());
        assert_eq!(pick(&m, &opts().l0_compaction_trigger(0)), None);
    }

    #[test]
    fn oversized_level_pushes_its_largest_table_down() {
        let m = manifest(vec![
            meta(1, 1, "a", "f", 400),
            meta(2, 1, "g", "m", 900),
            meta(3, 1, "n", "z", 300),
            meta(4, 2, "h", "k", 100),
            meta(5, 2, "x", "z", 100),
        ]);
        let task = pick(&m, &opts()).unwrap();
        assert_eq!((task.level, task.output_level), (1, 2));
        assert_eq!(numbers(&task.inputs), vec![2]);
        assert_eq!(numbers(&task.overlaps), vec![4]);
    }

    #[test]
    fn level_within_budget_is_left_alone() {
        let m = manifest(vec![meta(1, 1, "a", "f", 400), meta(2, 1, "g", "m", 500)]);
        assert_eq!(pick(&m, &opts()), None);
    }

    #[test]
    fn bottom_level_is_never_pushed_further() {
        let m = manifest(vec![meta(1, 3, "a", "z", 10_000_000)]);
        assert_eq!(pick(&m, &opts()), None);
        // with only two levels the oversize level 1 is the bottom
        let m = manifest(vec![meta(1, 1, "a", "z", 10_000_000)]);
        assert_eq!(pick(&m, &opts().max_levels(2)), None);
    }

    #[test]
    fn full_compaction_merges_everything_into_the_bottom_level() {
        let m = manifest(vec![
            meta(1, 0, "a", "c", 10),
            meta(2, 1, "a", "b", 10),
            meta(3, 2, "c", "d", 10),
            meta(4, 3, "x", "z", 10),
        ]);
        let task = pick_full(&m, &opts()).unwrap();
        assert_eq!(task.output_level, 3);
        assert_eq!(numbers(&task.inputs), vec![1, 2, 3]);
        assert_eq!(numbers(&task.overlaps), vec![4]);
        assert!(pick_full(&Manifest::new(), &opts()).is_none());
    }

    #[test]
    fn tombstones_may_be_dropped_only_when_nothing_deeper_overlaps() {
        let m = manifest(vec![meta(1, 1, "a", "z", 10), meta(2, 2, "m", "p", 10)]);
        assert!(!is_bottommost(&m, 1, b"a", b"z"));
        assert!(is_bottommost(&m, 1, b"a", b"l"));
        assert!(is_bottommost(&m, 2, b"a", b"z"));
        assert!(is_bottommost(&Manifest::new(), 1, b"a", b"z"));
    }

    // @@COMPACTION_TESTS
}
