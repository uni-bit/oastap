//! Commutative operation and response-status specification coverage tracker.

use std::collections::BTreeMap;

use crate::report::model::{
    CoverageItemReport, CoverageReport, CoverageStat, ResponseCoverageEntry,
    UndocumentedStatusEntry,
};
use crate::spec::Spec;
use crate::spec::model::{OperationId, StatusKey};

/// Per-operation coverage counters (commutative and associative under [`Coverage::merge`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperationCoverage {
    pub hits: u64,
    pub responses: BTreeMap<StatusKey, u64>,
    pub undocumented_statuses: BTreeMap<u16, u64>,
}

/// Aggregated specification coverage across all checked exchanges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coverage {
    pub operations: BTreeMap<OperationId, OperationCoverage>,
}

impl Coverage {
    /// Creates an empty [`Coverage`] accumulator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            operations: BTreeMap::new(),
        }
    }

    /// Records a single matched operation and its matched or undocumented response status.
    pub fn record(
        &mut self,
        op_id: OperationId,
        matched_status: Option<StatusKey>,
        undocumented_status: Option<u16>,
    ) {
        let entry = self.operations.entry(op_id).or_default();
        entry.hits += 1;
        if let Some(status_key) = matched_status {
            *entry.responses.entry(status_key).or_insert(0) += 1;
        }
        if let Some(code) = undocumented_status {
            *entry.undocumented_statuses.entry(code).or_insert(0) += 1;
        }
    }

    /// Commutatively merges another [`Coverage`] accumulator into `self`.
    pub fn merge(&mut self, other: Self) {
        for (op_id, other_op) in other.operations {
            let entry = self.operations.entry(op_id).or_default();
            entry.hits += other_op.hits;
            for (status_key, count) in other_op.responses {
                *entry.responses.entry(status_key).or_insert(0) += count;
            }
            for (code, count) in other_op.undocumented_statuses {
                *entry.undocumented_statuses.entry(code).or_insert(0) += count;
            }
        }
    }

    /// Materializes a deterministic [`CoverageReport`] against `spec`.
    ///
    /// Per `REQ-COV-01`, `StatusKey::Default` is excluded from the `responses` coverage
    /// denominator while still being listed in `items[].responses` if defined.
    #[must_use]
    pub fn to_report(&self, spec: &Spec) -> CoverageReport {
        let total_ops = spec.operations.len() as u64;
        let mut covered_ops = 0u64;
        let mut total_responses = 0u64;
        let mut covered_responses = 0u64;

        let mut items = Vec::with_capacity(spec.operations.len());

        for op in &spec.operations {
            let observed = self.operations.get(&op.id);
            let hits = observed.map_or(0, |o| o.hits);
            if hits > 0 {
                covered_ops += 1;
            }

            let mut response_entries = Vec::with_capacity(op.responses.entries.len());
            for &status_key in op.responses.entries.keys() {
                let status_hits = observed
                    .and_then(|o| o.responses.get(&status_key).copied())
                    .unwrap_or(0);
                if status_key != StatusKey::Default {
                    total_responses += 1;
                    if status_hits > 0 {
                        covered_responses += 1;
                    }
                }
                response_entries.push(ResponseCoverageEntry {
                    status: status_key.as_canonical_string(),
                    hits: status_hits,
                });
            }

            let undocumented_statuses = observed
                .map(|o| {
                    o.undocumented_statuses
                        .iter()
                        .map(|(&status, &count)| UndocumentedStatusEntry {
                            status,
                            hits: count,
                        })
                        .collect()
                })
                .unwrap_or_default();

            items.push(CoverageItemReport {
                method: op.method.as_str().to_owned(),
                path: op.template.raw.clone(),
                operation_id: op.operation_id.clone(),
                hits,
                responses: response_entries,
                undocumented_statuses,
            });
        }

        CoverageReport {
            operations: CoverageStat::new(covered_ops, total_ops),
            responses: CoverageStat::new(covered_responses, total_responses),
            items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{LoadOptions, Spec};

    const SAMPLE_SPEC: &str = r#"
openapi: 3.1.0
info:
  title: CovTest
  version: 1.0.0
paths:
  /a:
    get:
      responses:
        "200":
          description: ok
        "404":
          description: not found
        default:
          description: err
  /b:
    post:
      responses:
        "201":
          description: created
"#;

    #[test]
    fn excludes_default_from_response_denominator_and_merges_commutatively() {
        let spec = Spec::load_from_str("cov.yaml", SAMPLE_SPEC, &LoadOptions::default()).unwrap();

        let mut c1 = Coverage::new();
        c1.record(OperationId(0), Some(StatusKey::Exact(200)), None);
        c1.record(OperationId(0), Some(StatusKey::Default), None);

        let mut c2 = Coverage::new();
        c2.record(OperationId(1), None, Some(500));

        let mut ab = c1.clone();
        ab.merge(c2.clone());

        let mut ba = c2;
        ba.merge(c1);
        assert_eq!(ab, ba);

        let report = ab.to_report(&spec);
        // Operations: 2/2 covered (both /a and /b received hits).
        assert_eq!(report.operations.covered, 2);
        assert_eq!(report.operations.total, 2);
        // Responses: 200, 404, 201 = 3 total (`default` excluded), 1 covered (200).
        assert_eq!(report.responses.total, 3);
        assert_eq!(report.responses.covered, 1);
        assert_eq!(report.items[1].undocumented_statuses.len(), 1);
        assert_eq!(report.items[1].undocumented_statuses[0].status, 500);
    }
}
