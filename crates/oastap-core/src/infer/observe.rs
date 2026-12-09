//! Folding observed responses into a deterministic [`ShapeStore`].
//!
//! Observations are bucketed by `(operation, status)` ([`ShapeKey`]). Inside a bucket the
//! status itself is counted independently of any body (so bodiless or non-JSON responses still
//! document an undocumented status), and JSON bodies are kept per media type ([`BodyEntry`]) so
//! that each body is analyzed against the schema the engine actually selected for it.

use std::collections::BTreeMap;

use serde_json::Value;

use super::shape::{MAX_TRACKED_PROPERTIES, Shape};
use crate::check::ObservedResponseJson;
use crate::pointer::JsonPointer;
use crate::spec::OperationId;

/// Key of one observation bucket: a matched operation and the concrete response status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShapeKey {
    pub operation: OperationId,
    pub status: u16,
}

/// Number of observed values per position of a body (a commutative monoid under
/// [`SampleCounts::merge`]).
///
/// Kept apart from [`Shape`] so that the shape lattice stays idempotent. The tree mirrors the
/// shape: `props` holds the per-key counts of objects observed at this position (dropped once
/// more than [`MAX_TRACKED_PROPERTIES`] distinct keys were seen, like
/// [`super::ObjectShape::overflow`]), `items` the counts of all array elements.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SampleCounts {
    /// Number of values observed at this position.
    pub samples: u64,
    /// Per-key counts of object values at this position.
    pub props: BTreeMap<String, SampleCounts>,
    /// Counts of array elements at this position (`None` when no element was observed).
    pub items: Option<Box<SampleCounts>>,
    /// More than [`MAX_TRACKED_PROPERTIES`] distinct keys were observed (`props` is empty).
    pub overflowed: bool,
}

impl SampleCounts {
    /// Counts of a single value.
    #[must_use]
    pub fn of(value: &Value) -> Self {
        let mut out = Self {
            samples: 1,
            ..Self::default()
        };
        match value {
            Value::Object(map) if map.len() > MAX_TRACKED_PROPERTIES => out.overflowed = true,
            Value::Object(map) => {
                out.props = map.iter().map(|(k, v)| (k.clone(), Self::of(v))).collect();
            }
            Value::Array(items) => {
                out.items = items
                    .iter()
                    .map(Self::of)
                    .reduce(|mut acc, c| {
                        acc.merge(&c);
                        acc
                    })
                    .map(Box::new);
            }
            _ => {}
        }
        out
    }

    /// Adds `other` into `self` (commutative and associative).
    pub fn merge(&mut self, other: &Self) {
        self.samples += other.samples;
        if self.overflowed || other.overflowed {
            self.overflowed = true;
            self.props.clear();
        } else {
            for (key, counts) in &other.props {
                self.props
                    .entry(key.clone())
                    .and_modify(|existing| existing.merge(counts))
                    .or_insert_with(|| counts.clone());
            }
            if self.props.len() > MAX_TRACKED_PROPERTIES {
                self.overflowed = true;
                self.props.clear();
            }
        }
        match (&mut self.items, &other.items) {
            (Some(mine), Some(theirs)) => mine.merge(theirs),
            (None, Some(theirs)) => self.items = Some(theirs.clone()),
            _ => {}
        }
    }

    /// Number of times property `name` was observed (0 when unknown or overflowed).
    #[must_use]
    pub fn prop_samples(&self, name: &str) -> u64 {
        self.props.get(name).map_or(0, |c| c.samples)
    }
}

/// Joined observations of one response body media type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyEntry {
    /// Unresolved schema usage pointer in the normalized document (`.../content/<media>/schema`)
    /// or `None` when the status is undocumented / the media type declares no schema.
    pub usage_pointer: Option<JsonPointer>,
    /// Join of all observed body shapes.
    pub shape: Shape,
    /// Observation counts per body position.
    pub counts: SampleCounts,
    /// Number of bodies reported as `OT-RES-BODY-SCHEMA`.
    pub violations: u64,
}

impl BodyEntry {
    /// Number of observed bodies.
    #[must_use]
    pub fn samples(&self) -> u64 {
        self.counts.samples
    }

    fn merge(&mut self, other: &Self) {
        self.shape.join_in_place(&other.shape);
        self.counts.merge(&other.counts);
        self.violations += other.violations;
        // Keep the smallest pointer so the result does not depend on arrival order (all
        // observations of one media type share the same pointer in practice).
        if let Some(ptr) = &other.usage_pointer
            && self.usage_pointer.as_ref().is_none_or(|cur| ptr < cur)
        {
            self.usage_pointer = Some(ptr.clone());
        }
    }
}

/// Joined observations for one [`ShapeKey`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShapeEntry {
    /// Number of observed responses with this status (with or without a body).
    pub samples: u64,
    /// JSON bodies keyed by media type (documented `content` key, or the observed media type
    /// for an undocumented status).
    pub bodies: BTreeMap<String, BodyEntry>,
}

impl ShapeEntry {
    /// Merges another entry into `self` (commutative and associative).
    pub fn merge(&mut self, other: &Self) {
        self.samples += other.samples;
        for (media, body) in &other.bodies {
            match self.bodies.get_mut(media) {
                Some(existing) => existing.merge(body),
                None => {
                    self.bodies.insert(media.clone(), body.clone());
                }
            }
        }
    }
}

/// Commutative store of observed responses keyed by `(operation, status)`.
///
/// Workers may build independent stores and [`ShapeStore::merge`] them in any order: the result
/// is identical because [`Shape::join`] is commutative/associative and counts add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShapeStore {
    entries: BTreeMap<ShapeKey, ShapeEntry>,
}

impl ShapeStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one observation produced by [`crate::check::Engine::check`].
    pub fn record(&mut self, obs: &ObservedResponseJson) {
        let mut entry = ShapeEntry {
            samples: 1,
            bodies: BTreeMap::new(),
        };
        if let (Some(media), Some(body)) = (&obs.media_type, &obs.body) {
            entry.bodies.insert(
                media.clone(),
                BodyEntry {
                    usage_pointer: obs.usage_pointer.clone(),
                    shape: Shape::of(body),
                    counts: SampleCounts::of(body),
                    violations: u64::from(obs.schema_violation),
                },
            );
        }
        self.merge_entry(
            ShapeKey {
                operation: obs.operation_id,
                status: obs.status,
            },
            &entry,
        );
    }

    fn merge_entry(&mut self, key: ShapeKey, entry: &ShapeEntry) {
        match self.entries.get_mut(&key) {
            Some(existing) => existing.merge(entry),
            None => {
                self.entries.insert(key, entry.clone());
            }
        }
    }

    /// Merges another store into `self` (commutative and associative).
    pub fn merge(&mut self, other: Self) {
        for (key, entry) in other.entries {
            match self.entries.get_mut(&key) {
                Some(existing) => existing.merge(&entry),
                None => {
                    self.entries.insert(key, entry);
                }
            }
        }
    }

    /// Iterates entries in deterministic key order.
    pub fn iter(&self) -> impl Iterator<Item = (&ShapeKey, &ShapeEntry)> {
        self.entries.iter()
    }

    /// Number of `(operation, status)` buckets.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when nothing has been observed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    fn obs(status: u16, media: Option<&str>, body: Option<Value>) -> ObservedResponseJson {
        ObservedResponseJson {
            operation_id: OperationId(0),
            status,
            media_type: media.map(str::to_owned),
            usage_pointer: media.map(|m| JsonPointer::root().push("c").push(m)),
            schema_pointer: None,
            body,
            schema_violation: false,
        }
    }

    #[test]
    fn merge_is_order_independent() {
        let bodies = [
            json!({"a": 1}),
            json!({"a": null, "b": "x"}),
            json!({"c": []}),
        ];
        let observations: Vec<ObservedResponseJson> = bodies
            .iter()
            .map(|b| obs(200, Some("application/json"), Some(b.clone())))
            .collect();

        let mut forward = ShapeStore::new();
        for o in &observations {
            forward.record(o);
        }

        let mut left = ShapeStore::new();
        left.record(&observations[2]);
        let mut right = ShapeStore::new();
        right.record(&observations[1]);
        right.record(&observations[0]);
        left.merge(right);

        assert_eq!(forward, left);
        let entry = forward.iter().next().unwrap().1;
        assert_eq!(entry.samples, 3);
        let body = &entry.bodies["application/json"];
        assert_eq!(body.samples(), 3);
        assert_eq!(body.counts.prop_samples("a"), 2);
        assert_eq!(body.counts.prop_samples("c"), 1);
    }

    #[test]
    fn media_types_and_bodiless_statuses_are_kept_apart() {
        let mut store = ShapeStore::new();
        store.record(&obs(200, Some("application/json"), Some(json!("ok"))));
        store.record(&obs(200, Some("application/vnd.x+json"), Some(json!(2))));
        store.record(&obs(204, None, None));
        let entries: Vec<_> = store.iter().collect();
        assert_eq!(entries.len(), 2);
        let ok = entries[0].1;
        assert_eq!(ok.bodies.len(), 2);
        assert_eq!(
            ok.bodies["application/json"].shape.types,
            super::super::TypeMask::STRING
        );
        assert_eq!(
            ok.bodies["application/vnd.x+json"].shape.types,
            super::super::TypeMask::INTEGER
        );
        assert_eq!(entries[1].0.status, 204);
        assert_eq!(entries[1].1.samples, 1);
        assert!(entries[1].1.bodies.is_empty());
    }

    #[test]
    fn nested_counts_follow_the_position() {
        let counts = [json!({"n": {}}), json!({}), json!({"l": [1, 2, 3]})]
            .iter()
            .map(SampleCounts::of)
            .reduce(|mut a, b| {
                a.merge(&b);
                a
            })
            .unwrap();
        assert_eq!(counts.samples, 3);
        assert_eq!(counts.prop_samples("n"), 1);
        assert_eq!(counts.props["l"].items.as_ref().unwrap().samples, 3);
    }

    fn wide(range: std::ops::Range<usize>) -> Value {
        Value::Object(range.map(|i| (format!("k{i:04}"), json!(i))).collect())
    }

    proptest! {
        /// Any split of the observations across workers, merged in any order, yields the same
        /// store, also when dictionary-like objects cross the tracking bound.
        #[test]
        fn worker_split_and_merge_order_do_not_matter(
            ranges in prop::collection::vec((0usize..1400, 0usize..700), 1..6),
            split in any::<u64>(),
        ) {
            let observations: Vec<ObservedResponseJson> = ranges
                .iter()
                .map(|(start, len)| obs(200, Some("application/json"), Some(wide(*start..start + len))))
                .collect();
            let mut serial = ShapeStore::new();
            for o in &observations {
                serial.record(o);
            }
            let mut workers = [ShapeStore::new(), ShapeStore::new(), ShapeStore::new()];
            for (i, o) in observations.iter().enumerate() {
                let w = usize::try_from((split >> (2 * i)) % 3).unwrap();
                workers[w].record(o);
            }
            let [a, b, c] = workers;
            let mut forward = a.clone();
            forward.merge(b.clone());
            forward.merge(c.clone());
            let mut backward = c;
            backward.merge(b);
            backward.merge(a);
            prop_assert_eq!(&serial, &forward);
            prop_assert_eq!(&serial, &backward);
            let body = &serial.iter().next().unwrap().1.bodies["application/json"];
            prop_assert!(body.counts.props.len() <= MAX_TRACKED_PROPERTIES);
            let overflowed = body.shape.object.as_ref().is_some_and(|o| o.is_overflowed());
            prop_assert_eq!(overflowed, body.counts.overflowed);
        }
    }
}
