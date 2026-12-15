//! The ext4 release gate for the `keyed-durable` group (spec "Performance
//! contract and bench (T3, G-2)", KINTEG-015e).
//!
//! The gate takes several runs of the group, the median p95 of each gated
//! metric across them, and compares it with the budget. It is evaluated only
//! on ext4 with durability measured; another disk filesystem (APFS) is
//! reported only, and a memory filesystem can never pass.

use serde::{Deserialize, Serialize};

use crate::filesystem::durability_measured;
use crate::workloads::WorkloadGroup;

/// The metrics the gate checks, in report order.
pub const GATED_METRICS: [&str; 2] = ["ordinary-append-mixed", "keyed-append-replay"];

/// Each gated metric's median p95 must be strictly below this (1 ms).
pub const P95_BUDGET_US: f64 = 1_000.0;

/// The filesystem the gate is evaluated on.
pub const GATE_FILESYSTEM: &str = "ext4";

/// The gate's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GateOutcome {
    /// ext4, durability measured, every gated median under budget.
    Pass,
    /// ext4, durability measured, a gated median at or over budget. Blocks
    /// the release and returns the decision to the maintainer.
    Fail,
    /// Another disk filesystem: the numbers are reported, not gated.
    NotApplicable,
    /// A memory or unknown filesystem: no real fsync, so it cannot pass.
    NotMeasured,
}

impl GateOutcome {
    /// Whether the command should exit successfully.
    #[must_use]
    pub fn exit_ok(self) -> bool {
        matches!(self, Self::Pass | Self::NotApplicable)
    }
}

/// One gated metric's median and whether it met the budget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateCheck {
    pub metric: String,
    pub median_p95_us: f64,
    /// Each run's p95, in run order.
    pub run_p95_us: Vec<f64>,
    pub passed: bool,
}

/// The gate's verdict with the evidence behind it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Gate {
    pub outcome: GateOutcome,
    pub filesystem: String,
    pub durability_measured: bool,
    pub runs: usize,
    pub budget_p95_us: f64,
    pub checks: Vec<GateCheck>,
    pub reason: String,
}

/// The median of `values`; the mean of the middle two for an even count.
///
/// # Panics
/// On an empty slice.
#[must_use]
pub fn median(values: &[f64]) -> f64 {
    assert!(!values.is_empty(), "median of no values");
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    } else {
        sorted[middle]
    }
}

/// Evaluate the gate over `runs` of the `keyed-durable` group.
///
/// # Errors
/// When there are no runs, a run has no durability record, lacks a gated
/// metric, has no samples for one or spooled any of its writes (an
/// incomplete run), the runs were made on different filesystems, or a run's
/// `durabilityMeasured` disagrees with its filesystem's classification.
pub fn evaluate(runs: &[WorkloadGroup]) -> Result<Gate, String> {
    let first = runs.first().ok_or("the gate needs at least one run")?;
    let durability = first
        .durability
        .as_ref()
        .ok_or_else(|| format!("run 1 of '{}' has no durability record", first.name))?;
    for (index, run) in runs.iter().enumerate() {
        let record = run
            .durability
            .as_ref()
            .ok_or_else(|| format!("run {} has no durability record", index + 1))?;
        let filesystem = record.filesystem.as_str();
        if filesystem != durability.filesystem {
            return Err(format!(
                "run {} is on filesystem '{filesystem}', run 1 on '{}'",
                index + 1,
                durability.filesystem
            ));
        }
        // The verdict below reads run 1's flag; with every run on the same
        // filesystem, this check makes every run's flag agree with it.
        let expected = durability_measured(filesystem);
        if record.durability_measured != expected {
            return Err(format!(
                "run {} records durabilityMeasured {} on '{filesystem}', which is {}",
                index + 1,
                record.durability_measured,
                if expected {
                    "a disk filesystem"
                } else {
                    "not a disk filesystem"
                }
            ));
        }
    }

    let mut checks = Vec::with_capacity(GATED_METRICS.len());
    for metric in GATED_METRICS {
        let run_p95_us = runs
            .iter()
            .enumerate()
            .map(|(index, run)| {
                let found = run
                    .metrics
                    .iter()
                    .find(|m| m.name == metric)
                    .ok_or_else(|| format!("run {} has no '{metric}' metric", index + 1))?;
                // A spooled write never reached the daemon, and the next
                // delivered call replays it, so the samples are not daemon
                // appends alone.
                if found.spooled > 0 {
                    return Err(format!(
                        "run {} is incomplete: {} '{metric}' writes were spooled, not \
                         delivered to the daemon",
                        index + 1,
                        found.spooled
                    ));
                }
                // An empty metric reports a p95 of 0, which would pass.
                if found.latency.samples == 0 {
                    return Err(format!("run {} has no samples for '{metric}'", index + 1));
                }
                Ok(found.latency.p95_us)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let median_p95_us = median(&run_p95_us);
        checks.push(GateCheck {
            metric: metric.to_string(),
            median_p95_us,
            run_p95_us,
            passed: median_p95_us < P95_BUDGET_US,
        });
    }

    let (outcome, reason) = if !durability.durability_measured {
        (
            GateOutcome::NotMeasured,
            format!(
                "'{}' is not a disk filesystem, so no write reached stable storage",
                durability.filesystem
            ),
        )
    } else if durability.filesystem != GATE_FILESYSTEM {
        (
            GateOutcome::NotApplicable,
            format!(
                "the gate applies to {GATE_FILESYSTEM}; '{}' is reported only",
                durability.filesystem
            ),
        )
    } else if checks.iter().all(|check| check.passed) {
        (
            GateOutcome::Pass,
            format!("every gated median p95 is under {P95_BUDGET_US} us"),
        )
    } else {
        let over: Vec<&str> = checks
            .iter()
            .filter(|check| !check.passed)
            .map(|check| check.metric.as_str())
            .collect();
        (
            GateOutcome::Fail,
            format!(
                "median p95 at or over {P95_BUDGET_US} us for {}; the release is blocked",
                over.join(", ")
            ),
        )
    };

    Ok(Gate {
        outcome,
        filesystem: durability.filesystem.clone(),
        durability_measured: durability.durability_measured,
        runs: runs.len(),
        budget_p95_us: P95_BUDGET_US,
        checks,
        reason,
    })
}
