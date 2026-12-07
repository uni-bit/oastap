//! Join-semilattice of observed JSON value shapes (`docs/algorithms.md` §5.1).
//!
//! A [`Shape`] over-approximates every JSON value it was built from. [`Shape::join`] is
//! commutative, associative, and idempotent, so shapes collected by independent workers (or
//! from HAR entries in any order) always fold into the same result.
//!
//! The public fields are plain data. Values built by hand must respect the same invariants as
//! the values produced by [`Shape::of`] and [`Shape::join`] (`INTEGER | NUMBER` never set
//! together, `object` present iff `types` contains `OBJECT`, at most
//! [`MAX_TRACKED_PROPERTIES`] tracked keys); the lattice laws are only guaranteed for such
//! normalized values.

use std::collections::{BTreeMap, BTreeSet};

use bitflags::bitflags;
use serde_json::{Number, Value};

/// Maximum number of distinct property names tracked per object position.
///
/// Beyond this bound the position is treated as dictionary-like: the per-key shapes collapse
/// into a single joined value shape ([`ObjectShape::overflow`]), so long-running observation
/// (proxy sessions) cannot grow without limit. The bound is a constant so that the collapse is a
/// closure operator on the lattice and joins stay order independent.
pub const MAX_TRACKED_PROPERTIES: usize = 1000;

/// Returns `true` when JSON Schema Draft 2020-12 classifies `n` as an `integer`.
///
/// Mirrors the validator: any number with a zero fractional part is an integer, including
/// `1.0`, `1e0`, and `-0.0` (`serde_json` keeps those as floating point values).
#[must_use]
pub fn is_integral(n: &Number) -> bool {
    n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
}

bitflags! {
    /// Set of JSON Schema primitive types observed for a value position.
    ///
    /// The empty mask is ⊥ (nothing observed). `INTEGER` and `NUMBER` are never set together:
    /// [`TypeMask::normalized`] folds `INTEGER | NUMBER` into `NUMBER`.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub struct TypeMask: u8 {
        const NULL = 1;
        const BOOLEAN = 1 << 1;
        const INTEGER = 1 << 2;
        const NUMBER = 1 << 3;
        const STRING = 1 << 4;
        const ARRAY = 1 << 5;
        const OBJECT = 1 << 6;
    }
}

impl TypeMask {
    /// Canonical emission order of JSON Schema type names (deterministic output).
    pub const ORDERED: [(Self, &'static str); 7] = [
        (Self::STRING, "string"),
        (Self::INTEGER, "integer"),
        (Self::NUMBER, "number"),
        (Self::BOOLEAN, "boolean"),
        (Self::ARRAY, "array"),
        (Self::OBJECT, "object"),
        (Self::NULL, "null"),
    ];

    /// Applies the numeric normalization `join(Integer, Number) = Number`.
    #[must_use]
    pub fn normalized(self) -> Self {
        if self.contains(Self::NUMBER) {
            self - Self::INTEGER
        } else {
            self
        }
    }

    /// Maps a JSON Schema `type` keyword value to its mask bit.
    #[must_use]
    pub fn from_type_name(name: &str) -> Option<Self> {
        Self::ORDERED
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(bit, _)| *bit)
    }

    /// Returns JSON Schema type names in canonical order.
    #[must_use]
    pub fn type_names(self) -> Vec<&'static str> {
        Self::ORDERED
            .iter()
            .filter(|(bit, _)| self.contains(*bit))
            .map(|(_, n)| *n)
            .collect()
    }
}

/// Object-specific part of a [`Shape`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ObjectShape {
    /// Union of observed property names, each with the join of its value shapes.
    ///
    /// Empty once the position overflowed (see [`ObjectShape::overflow`]).
    pub props: BTreeMap<String, Shape>,
    /// Intersection of property names: keys present in **every** observed object.
    ///
    /// Carries no occurrence counter so that `a.join(&a) == a` holds exactly. Its size is
    /// bounded by a single observed object, so it is kept even after an overflow.
    pub always: BTreeSet<String>,
    /// `Some(join of every property value)` once more than [`MAX_TRACKED_PROPERTIES`] distinct
    /// keys were observed at this position (dictionary-like object). Overflow is monotone: it
    /// never reverts to per-key tracking.
    pub overflow: Option<Box<Shape>>,
}

impl ObjectShape {
    /// Builds an object shape from per-key shapes, collapsing it when too many keys exist.
    fn from_props(props: BTreeMap<String, Shape>, always: BTreeSet<String>) -> Self {
        if props.len() > MAX_TRACKED_PROPERTIES {
            let values = props.values().fold(Shape::bottom(), |mut acc, s| {
                acc.join_in_place(s);
                acc
            });
            Self {
                props: BTreeMap::new(),
                always,
                overflow: Some(Box::new(values)),
            }
        } else {
            Self {
                props,
                always,
                overflow: None,
            }
        }
    }

    /// Returns `true` when the position is tracked as a dictionary (too many distinct keys).
    #[must_use]
    pub fn is_overflowed(&self) -> bool {
        self.overflow.is_some()
    }

    /// Join of every value shape tracked at this position.
    fn all_values(&self) -> Shape {
        let mut acc = self.overflow.as_deref().cloned().unwrap_or_default();
        for shape in self.props.values() {
            acc.join_in_place(shape);
        }
        acc
    }

    /// Joins two object shapes (`props`: union with per-key join, `always`: intersection).
    ///
    /// When the union exceeds [`MAX_TRACKED_PROPERTIES`] keys (or either side already
    /// overflowed), the result is the overflow state holding the join of all values.
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        let always = self.always.intersection(&other.always).cloned().collect();
        if self.is_overflowed() || other.is_overflowed() {
            let mut values = self.all_values();
            values.join_in_place(&other.all_values());
            return Self {
                props: BTreeMap::new(),
                always,
                overflow: Some(Box::new(values)),
            };
        }
        let mut props = self.props.clone();
        for (key, shape) in &other.props {
            props
                .entry(key.clone())
                .and_modify(|existing| existing.join_in_place(shape))
                .or_insert_with(|| shape.clone());
        }
        Self::from_props(props, always)
    }

    /// Partial order of the lattice: `self <= other` iff `self.join(other) == other`.
    #[must_use]
    pub fn le(&self, other: &Self) -> bool {
        if !other.always.is_subset(&self.always) {
            return false;
        }
        match (&self.overflow, &other.overflow) {
            (Some(_), None) => false,
            (Some(mine), Some(theirs)) => mine.le(theirs),
            (None, Some(theirs)) => self.props.values().all(|shape| shape.le(theirs)),
            (None, None) => self.props.iter().all(|(key, shape)| {
                other
                    .props
                    .get(key)
                    .is_some_and(|other_shape| shape.le(other_shape))
            }),
        }
    }
}

/// Abstract shape of a set of JSON values (join-semilattice element).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Shape {
    /// Observed primitive types (empty = ⊥).
    pub types: TypeMask,
    /// Present iff `types` contains [`TypeMask::OBJECT`].
    pub object: Option<Box<ObjectShape>>,
    /// Join of all observed array elements; `None` (⊥) when only empty arrays were seen.
    pub array_items: Option<Box<Shape>>,
}

impl Shape {
    /// The bottom element ⊥ (no observation).
    #[must_use]
    pub fn bottom() -> Self {
        Self::default()
    }

    /// Returns `true` for ⊥.
    #[must_use]
    pub fn is_bottom(&self) -> bool {
        self.types.is_empty()
    }

    /// Abstracts a single JSON value.
    #[must_use]
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Null => Self::primitive(TypeMask::NULL),
            Value::Bool(_) => Self::primitive(TypeMask::BOOLEAN),
            Value::Number(n) => {
                if is_integral(n) {
                    Self::primitive(TypeMask::INTEGER)
                } else {
                    Self::primitive(TypeMask::NUMBER)
                }
            }
            Value::String(_) => Self::primitive(TypeMask::STRING),
            Value::Array(items) => {
                let joined = items.iter().fold(Self::bottom(), |acc, item| {
                    let mut acc = acc;
                    acc.join_in_place(&Self::of(item));
                    acc
                });
                Self {
                    types: TypeMask::ARRAY,
                    object: None,
                    array_items: (!joined.is_bottom()).then(|| Box::new(joined)),
                }
            }
            Value::Object(map) => {
                let props: BTreeMap<String, Self> =
                    map.iter().map(|(k, v)| (k.clone(), Self::of(v))).collect();
                let always = props.keys().cloned().collect();
                Self {
                    types: TypeMask::OBJECT,
                    object: Some(Box::new(ObjectShape::from_props(props, always))),
                    array_items: None,
                }
            }
        }
    }

    fn primitive(types: TypeMask) -> Self {
        Self {
            types,
            object: None,
            array_items: None,
        }
    }

    /// Least upper bound of `self` and `other`.
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        let mut out = self.clone();
        out.join_in_place(other);
        out
    }

    /// In-place variant of [`Shape::join`].
    pub fn join_in_place(&mut self, other: &Self) {
        self.types = (self.types | other.types).normalized();
        self.object = match (self.object.take(), &other.object) {
            (Some(a), Some(b)) => Some(Box::new(a.join(b))),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        self.array_items = match (self.array_items.take(), &other.array_items) {
            (Some(mut a), Some(b)) => {
                a.join_in_place(b);
                Some(a)
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
    }

    /// Partial order of the lattice: `self <= other` iff `self.join(other) == other`.
    #[must_use]
    pub fn le(&self, other: &Self) -> bool {
        if (self.types | other.types).normalized() != other.types {
            return false;
        }
        let object_le = match (&self.object, &other.object) {
            (Some(a), Some(b)) => a.le(b),
            (Some(_), None) => false,
            (None, _) => true,
        };
        let items_le = match (&self.array_items, &other.array_items) {
            (Some(a), Some(b)) => a.le(b),
            (Some(_), None) => false,
            (None, _) => true,
        };
        object_le && items_le
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    #[test]
    fn integer_joined_with_number_is_number() {
        let joined = Shape::of(&json!(1)).join(&Shape::of(&json!(1.5)));
        assert_eq!(joined.types, TypeMask::NUMBER);
        assert!(Shape::of(&json!(3)).le(&joined));
    }

    #[test]
    fn object_join_tracks_union_and_intersection() {
        let a = Shape::of(&json!({"id": 1, "name": "x"}));
        let b = Shape::of(&json!({"id": 2, "tag": null}));
        let joined = a.join(&b);
        let obj = joined.object.as_ref().unwrap();
        assert_eq!(
            obj.props.keys().cloned().collect::<Vec<_>>(),
            ["id", "name", "tag"]
        );
        assert_eq!(obj.always.iter().cloned().collect::<Vec<_>>(), ["id"]);
    }

    #[test]
    fn empty_array_items_stay_bottom() {
        let s = Shape::of(&json!([]));
        assert_eq!(s.types, TypeMask::ARRAY);
        assert!(s.array_items.is_none());
        let t = s.join(&Shape::of(&json!(["a"])));
        assert_eq!(t.array_items.unwrap().types, TypeMask::STRING);
    }

    fn arb_json() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            (-5i64..5).prop_map(|n| json!(n)),
            (-5.0f64..5.0).prop_map(|f| json!(f + 0.5)),
            "[a-c]{0,2}".prop_map(Value::String),
        ];
        leaf.prop_recursive(3, 24, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::btree_map("[a-d]", inner, 0..4)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    /// `arb_shape`: joins of 1..=3 abstracted values (exactly the reachable lattice elements).
    fn arb_shape() -> impl Strategy<Value = Shape> {
        prop::collection::vec(arb_json(), 1..=3).prop_map(|values| {
            values
                .iter()
                .fold(Shape::bottom(), |acc, v| acc.join(&Shape::of(v)))
        })
    }

    /// Normalized type masks (never `INTEGER | NUMBER`), possibly empty.
    fn arb_mask() -> impl Strategy<Value = TypeMask> {
        (0u8..128).prop_map(|bits| TypeMask::from_bits_truncate(bits).normalized())
    }

    /// Lattice elements generated **directly** (not through `join`), so shapes that `join` could
    /// never produce on its own still exercise the laws: both children set at once, `always`
    /// strictly smaller than `props`, overflowed objects, and the bottom element.
    fn arb_shape_direct() -> impl Strategy<Value = Shape> {
        let leaf = arb_mask().prop_map(|types| Shape {
            types: types - TypeMask::OBJECT,
            object: None,
            array_items: None,
        });
        leaf.prop_recursive(3, 32, 4, |inner| {
            let non_bottom = inner
                .clone()
                .prop_filter("non-bottom child", |s| !s.is_bottom());
            (
                arb_mask(),
                prop::collection::btree_map("[a-d]", non_bottom.clone(), 0..4),
                prop::collection::btree_set("[a-d]", 0..4),
                prop::option::of(non_bottom.clone()),
                prop::option::of(non_bottom),
                any::<bool>(),
            )
                .prop_map(|(mask, props, always, overflow, items, with_object)| {
                    let mut types = mask;
                    let object = if with_object {
                        types |= TypeMask::OBJECT;
                        let object = if let Some(values) = overflow.filter(|_| props.len() % 2 == 1)
                        {
                            ObjectShape {
                                props: BTreeMap::new(),
                                always,
                                overflow: Some(Box::new(values)),
                            }
                        } else {
                            let always = always
                                .into_iter()
                                .filter(|k| props.contains_key(k))
                                .collect();
                            ObjectShape {
                                props,
                                always,
                                overflow: None,
                            }
                        };
                        Some(Box::new(object))
                    } else {
                        types -= TypeMask::OBJECT;
                        None
                    };
                    let array_items = if types.contains(TypeMask::ARRAY) {
                        items.map(Box::new)
                    } else {
                        None
                    };
                    Shape {
                        types: types.normalized(),
                        object,
                        array_items,
                    }
                })
        })
    }

    #[test]
    fn integral_numbers_follow_the_validator_classification() {
        for raw in [
            "1",
            "1.0",
            "1e0",
            "-0.0",
            "0",
            "-7",
            "1e300",
            "18446744073709551615",
        ] {
            let v: Value = serde_json::from_str(raw).unwrap();
            assert_eq!(Shape::of(&v).types, TypeMask::INTEGER, "{raw}");
        }
        for raw in ["1.25", "-0.5", "1e-3"] {
            let v: Value = serde_json::from_str(raw).unwrap();
            assert_eq!(Shape::of(&v).types, TypeMask::NUMBER, "{raw}");
        }
    }

    fn integer_validator() -> jsonschema::Validator {
        jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .build(&json!({"type": "integer"}))
            .unwrap()
    }

    fn arb_number() -> impl Strategy<Value = Value> {
        prop_oneof![
            any::<i64>().prop_map(|n| json!(n)),
            any::<u64>().prop_map(|n| json!(n)),
            (-1_000_000i64..1_000_000).prop_map(|n| json!(n as f64)),
            (-1_000_000i64..1_000_000, 1u32..4)
                .prop_map(|(n, d)| json!(n as f64 / f64::from(10u32.pow(d)))),
            any::<f64>()
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(|f| json!(f)),
            prop_oneof![
                Just("1.0"),
                Just("1e0"),
                Just("-0.0"),
                Just("2.50"),
                Just("9007199254740993.0")
            ]
            .prop_map(|raw| serde_json::from_str::<Value>(raw).unwrap()),
        ]
    }

    #[test]
    fn overflowed_objects_collapse_monotonically() {
        let object = |range: std::ops::Range<usize>| -> Value {
            Value::Object(range.map(|i| (format!("k{i:04}"), json!(i))).collect())
        };
        let a = Shape::of(&object(0..600));
        let b = Shape::of(&object(400..1100));
        let c = Shape::of(&object(1000..1200));
        assert!(!a.object.as_ref().unwrap().is_overflowed());
        let ab = a.join(&b);
        let obj = ab.object.as_ref().unwrap();
        assert!(obj.is_overflowed());
        assert!(obj.props.is_empty());
        // `always` stays exact: the keys shared by both objects.
        assert_eq!(obj.always.len(), 200);
        assert!(obj.always.contains("k0400") && obj.always.contains("k0599"));
        assert_eq!(obj.overflow.as_ref().unwrap().types, TypeMask::INTEGER);
        assert_eq!(ab.join(&c), a.join(&b.join(&c)));
        assert_eq!(ab.join(&ab), ab);
        assert!(a.le(&ab) && b.le(&ab) && c.le(&ab.join(&c)));
        // A single oversized object overflows immediately but keeps its exact key set.
        let big = Shape::of(&object(0..MAX_TRACKED_PROPERTIES + 1));
        let big_obj = big.object.as_ref().unwrap();
        assert!(big_obj.is_overflowed());
        assert_eq!(big_obj.always.len(), MAX_TRACKED_PROPERTIES + 1);
    }

    fn arb_wide_object() -> impl Strategy<Value = Shape> {
        (0usize..1500, 0usize..900, any::<bool>()).prop_map(|(start, len, strings)| {
            let map = (start..start + len)
                .map(|i| {
                    let v = if strings && i % 7 == 0 {
                        json!("s")
                    } else {
                        json!(i)
                    };
                    (format!("k{i:04}"), v)
                })
                .collect();
            Shape::of(&Value::Object(map))
        })
    }

    proptest! {
        #[test]
        fn integer_abstraction_agrees_with_the_validator(v in arb_number()) {
            let validator = integer_validator();
            prop_assert_eq!(Shape::of(&v).types == TypeMask::INTEGER, validator.is_valid(&v), "{}", v);
        }

        #[test]
        fn direct_join_is_a_least_upper_bound(
            a in arb_shape_direct(),
            b in arb_shape_direct(),
            c in arb_shape_direct(),
        ) {
            prop_assert_eq!(a.join(&b), b.join(&a));
            prop_assert_eq!(a.join(&b).join(&c), a.join(&b.join(&c)));
            prop_assert_eq!(a.join(&a), a.clone());
            prop_assert_eq!(Shape::bottom().join(&a), a.clone());
            prop_assert_eq!(a.join(&Shape::bottom()), a.clone());
            prop_assert!(Shape::bottom().le(&a));
            let ab = a.join(&b);
            prop_assert!(a.le(&ab) && b.le(&ab));
            prop_assert_eq!(a.le(&b), ab == b);
            // Any common upper bound is above the join.
            let upper = ab.join(&c);
            prop_assert!(a.le(&upper) && b.le(&upper));
            prop_assert!(ab.le(&upper));
        }

        #[test]
        fn wide_objects_obey_the_laws_across_the_overflow_bound(
            a in arb_wide_object(),
            b in arb_wide_object(),
            c in arb_wide_object(),
        ) {
            prop_assert_eq!(a.join(&b), b.join(&a));
            prop_assert_eq!(a.join(&b).join(&c), a.join(&b.join(&c)));
            prop_assert_eq!(a.join(&a), a.clone());
            let abc = a.join(&b).join(&c);
            prop_assert!(a.le(&abc) && b.le(&abc) && c.le(&abc));
            let keys: BTreeSet<&String> = [&a, &b, &c]
                .iter()
                .flat_map(|s| s.object.as_ref().unwrap().always.iter())
                .collect();
            let obj = abc.object.as_ref().unwrap();
            prop_assert_eq!(obj.is_overflowed(), keys.len() > MAX_TRACKED_PROPERTIES);
            prop_assert!(obj.props.len() <= MAX_TRACKED_PROPERTIES);
        }
    }

    proptest! {
        #[test]
        fn join_is_commutative(a in arb_shape(), b in arb_shape()) {
            prop_assert_eq!(a.join(&b), b.join(&a));
        }

        #[test]
        fn join_is_associative(a in arb_shape(), b in arb_shape(), c in arb_shape()) {
            prop_assert_eq!(a.join(&b).join(&c), a.join(&b.join(&c)));
        }

        #[test]
        fn join_is_idempotent(a in arb_shape()) {
            prop_assert_eq!(a.join(&a), a);
        }

        #[test]
        fn every_observation_is_below_the_join(values in prop::collection::vec(arb_json(), 1..6)) {
            let joined = values.iter().fold(Shape::bottom(), |acc, v| acc.join(&Shape::of(v)));
            for v in &values {
                prop_assert!(Shape::of(v).le(&joined));
            }
        }

        #[test]
        fn le_agrees_with_join(a in arb_shape(), b in arb_shape()) {
            prop_assert_eq!(a.le(&b), a.join(&b) == b);
            prop_assert!(a.le(&a.join(&b)));
        }
    }
}
