//! This module implements Nix attribute sets. They have flexible
//! backing implementations, as they are used in very versatile
//! use-cases that are all exposed the same way in the language
//! surface.
//!
//! Due to this, construction and management of attribute sets has
//! some peculiarities that are encapsulated within this module.
use std::borrow::Borrow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, hash_map};
use std::iter::FromIterator;
use std::rc::Rc;
use std::sync::LazyLock;

use bstr::{BStr, ByteSlice};
use codemap::Span;
use itertools::Itertools as _;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Deserialize;
use serde::de::{Deserializer, Error, Visitor};

use super::TotalDisplay;
use super::Value;
use super::string::NixString;
use super::thunk::ThunkSet;
use crate::CatchableErrorKind;
use crate::errors::ErrorKind;

static NAME: LazyLock<NixString> = LazyLock::new(|| "name".into());
static VALUE: LazyLock<NixString> = LazyLock::new(|| "value".into());

#[cfg(test)]
mod tests;

const OVERLAY_MIN_BASE_LEN: usize = 32;
const OVERLAY_MAX_DEPTH: u8 = 8;

#[derive(Debug, Deserialize, Default)]
pub(super) enum AttrsRep {
    #[default]
    Empty,

    Map {
        attrs: FxHashMap<NixString, Value>,

        #[serde(skip)]
        pos: Option<Box<FxHashMap<NixString, Span>>>,

        #[serde(skip)]
        sorted_keys: OnceCell<Box<[NixString]>>,
    },

    /// Bounded persistent overlay representing `base // delta` without cloning a large shared `base`.
    #[serde(skip)]
    Overlay {
        base: Rc<AttrsRep>,
        delta: FxHashMap<NixString, Value>,
        delta_pos: Option<Box<FxHashMap<NixString, Span>>>,
        len: usize,
        depth: u8,
    },

    /// Warning: this represents a **two**-attribute attrset, with
    /// attribute names "name" and "value", like `{name="foo";
    /// value="bar";}`, *not* `{foo="bar";}`!
    KV { name: Value, value: Value },
}

impl Clone for AttrsRep {
    fn clone(&self) -> Self {
        match self {
            AttrsRep::Empty => AttrsRep::Empty,
            AttrsRep::Map { attrs, pos, .. } => AttrsRep::Map {
                attrs: attrs.clone(),
                pos: pos.clone(),
                sorted_keys: OnceCell::new(),
            },
            AttrsRep::Overlay {
                base,
                delta,
                delta_pos,
                len,
                depth,
            } => AttrsRep::Overlay {
                base: Rc::clone(base),
                delta: delta.clone(),
                delta_pos: delta_pos.clone(),
                len: *len,
                depth: *depth,
            },
            AttrsRep::KV { name, value } => AttrsRep::KV {
                name: name.clone(),
                value: value.clone(),
            },
        }
    }
}

impl AttrsRep {
    fn select(&self, key: &BStr) -> Option<&Value> {
        let mut cur = self;
        loop {
            match cur {
                AttrsRep::Empty => return None,
                AttrsRep::KV { name, value } => {
                    return match &**key {
                        b"name" => Some(name),
                        b"value" => Some(value),
                        _ => None,
                    };
                }
                AttrsRep::Map { attrs, .. } => return attrs.get(key),
                AttrsRep::Overlay { base, delta, .. } => {
                    if let Some(val) = delta.get(key) {
                        return Some(val);
                    }
                    cur = base.as_ref();
                }
            }
        }
    }

    fn contains(&self, key: &BStr) -> bool {
        let mut cur = self;
        loop {
            match cur {
                AttrsRep::Empty => return false,
                AttrsRep::KV { .. } => return key == "name" || key == "value",
                AttrsRep::Map { attrs, .. } => return attrs.contains_key(key),
                AttrsRep::Overlay { base, delta, .. } => {
                    if delta.contains_key(key) {
                        return true;
                    }
                    cur = base.as_ref();
                }
            }
        }
    }

    fn len(&self) -> usize {
        match self {
            AttrsRep::Map { attrs, .. } => attrs.len(),
            AttrsRep::Overlay { len, .. } => *len,
            AttrsRep::Empty => 0,
            AttrsRep::KV { .. } => 2,
        }
    }

    fn overlay_depth(&self) -> u8 {
        match self {
            AttrsRep::Overlay { depth, .. } => *depth,
            _ => 0,
        }
    }

    fn get_attr_pos(&self, key: &BStr) -> Option<Span> {
        let mut cur = self;
        loop {
            match cur {
                AttrsRep::Map { pos, .. } => return pos.as_ref()?.get(key).copied(),
                AttrsRep::Overlay {
                    base,
                    delta,
                    delta_pos,
                    ..
                } => {
                    if delta.contains_key(key) {
                        return delta_pos.as_ref()?.get(key).copied();
                    }
                    cur = base.as_ref();
                }
                _ => return None,
            }
        }
    }

    fn collect_refs(&self) -> Vec<(&NixString, &Value)> {
        let mut out = Vec::with_capacity(self.len());
        let mut seen = FxHashSet::with_capacity_and_hasher(self.len(), rustc_hash::FxBuildHasher);
        let mut cur = self;
        loop {
            match cur {
                AttrsRep::Empty => break,
                AttrsRep::KV { name, value } => {
                    if seen.insert(&*NAME) {
                        out.push((&*NAME, name));
                    }
                    if seen.insert(&*VALUE) {
                        out.push((&*VALUE, value));
                    }
                    break;
                }
                AttrsRep::Map { attrs, .. } => {
                    for (k, v) in attrs {
                        if seen.insert(k) {
                            out.push((k, v));
                        }
                    }
                    break;
                }
                AttrsRep::Overlay { base, delta, .. } => {
                    for (k, v) in delta {
                        if seen.insert(k) {
                            out.push((k, v));
                        }
                    }
                    cur = base.as_ref();
                }
            }
        }
        out
    }

    fn flatten_owned(&self) -> (FxHashMap<NixString, Value>, Option<Box<FxHashMap<NixString, Span>>>) {
        let mut chain = Vec::new();
        let mut cur = self;
        loop {
            chain.push(cur);
            match cur {
                AttrsRep::Overlay { base, .. } => cur = base.as_ref(),
                _ => break,
            }
        }
        let mut attrs = FxHashMap::with_capacity_and_hasher(self.len(), rustc_hash::FxBuildHasher);
        let mut pos: Option<Box<FxHashMap<NixString, Span>>> = None;
        for layer in chain.into_iter().rev() {
            match layer {
                AttrsRep::Empty => {}
                AttrsRep::KV { name, value } => {
                    attrs.insert(NAME.clone(), name.clone());
                    attrs.insert(VALUE.clone(), value.clone());
                    if let Some(ref mut p) = pos {
                        p.remove(NAME.as_bstr());
                        p.remove(VALUE.as_bstr());
                    }
                }
                AttrsRep::Map {
                    attrs: m, pos: mp, ..
                } => {
                    for (k, v) in m {
                        attrs.insert(k.clone(), v.clone());
                    }
                    if let Some(ref mut p) = pos {
                        for k in m.keys() {
                            p.remove(k);
                        }
                    }
                    if let Some(mp) = mp {
                        let p = pos.get_or_insert_with(|| Box::new(FxHashMap::default()));
                        p.extend(mp.iter().map(|(k, &s)| (k.clone(), s)));
                    }
                }
                AttrsRep::Overlay {
                    delta, delta_pos, ..
                } => {
                    for (k, v) in delta {
                        attrs.insert(k.clone(), v.clone());
                    }
                    if let Some(ref mut p) = pos {
                        for k in delta.keys() {
                            p.remove(k);
                        }
                    }
                    if let Some(dp) = delta_pos {
                        let p = pos.get_or_insert_with(|| Box::new(FxHashMap::default()));
                        p.extend(dp.iter().map(|(k, &s)| (k.clone(), s)));
                    }
                }
            }
        }
        (attrs, pos.filter(|p| !p.is_empty()))
    }

    fn into_map_parts(self) -> (FxHashMap<NixString, Value>, Option<Box<FxHashMap<NixString, Span>>>) {
        match self {
            AttrsRep::Map { attrs, pos, .. } => (attrs, pos),
            other => other.flatten_owned(),
        }
    }
}

#[repr(transparent)]
#[derive(Clone, Debug, Default)]
pub struct NixAttrs(pub(super) Rc<AttrsRep>);

impl From<AttrsRep> for NixAttrs {
    fn from(rep: AttrsRep) -> Self {
        NixAttrs(Rc::new(rep))
    }
}

impl<K, V> FromIterator<(K, V)> for NixAttrs
where
    NixString: From<K>,
    Value: From<V>,
{
    fn from_iter<T>(iter: T) -> NixAttrs
    where
        T: IntoIterator<Item = (K, V)>,
    {
        AttrsRep::Map {
            attrs: iter
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            pos: None,
            sorted_keys: OnceCell::new(),
        }
        .into()
    }
}

impl From<BTreeMap<NixString, Value>> for NixAttrs {
    fn from(map: BTreeMap<NixString, Value>) -> Self {
        AttrsRep::Map {
            attrs: map.into_iter().collect(),
            pos: None,
            sorted_keys: OnceCell::new(),
        }
        .into()
    }
}

impl From<FxHashMap<NixString, Value>> for NixAttrs {
    fn from(map: FxHashMap<NixString, Value>) -> Self {
        AttrsRep::Map {
            attrs: map,
            pos: None,
            sorted_keys: OnceCell::new(),
        }
        .into()
    }
}

impl TotalDisplay for NixAttrs {
    fn total_fmt(&self, f: &mut std::fmt::Formatter<'_>, set: &mut ThunkSet) -> std::fmt::Result {
        if self.is_derivation() {
            write!(f, "«derivation")?;
            // We cant use the default TotalDisplay implementation, because nix doesn't put quotes
            // around the path here.
            if let Some(Value::Thunk(p)) = self.select("drvPath")
                && p.is_forced()
                && let Ok(drv) = p.value().to_contextful_str()
            {
                write!(f, " {}", drv.to_str_lossy())?;
            };
            return write!(f, "»");
        }

        if !self.is_empty() && !set.insert_ptr(Rc::as_ptr(&self.0) as *const ()) {
            return f.write_str("«repeated»");
        }

        f.write_str("{ ")?;

        for (name, value) in self.iter_sorted() {
            write!(f, "{} = ", name.ident_str())?;
            value.total_fmt(f, set)?;
            f.write_str("; ")?;
        }

        f.write_str("}")
    }
}

impl<'de> Deserialize<'de> for NixAttrs {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct MapVisitor;

        impl<'de> Visitor<'de> for MapVisitor {
            type Value = NixAttrs;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a valid Nix attribute set")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut stack_array = Vec::with_capacity(map.size_hint().unwrap_or(0) * 2);

                while let Some((key, value)) = map.next_entry()? {
                    stack_array.push(key);
                    stack_array.push(value);
                }

                Ok(NixAttrs::construct(stack_array.len() / 2, stack_array, &[])
                    .map_err(A::Error::custom)?
                    .expect("Catchable values are unreachable here"))
            }
        }

        deserializer.deserialize_map(MapVisitor)
    }
}

impl NixAttrs {
    pub fn empty() -> Self {
        AttrsRep::Empty.into()
    }

    /// Compare two attribute sets by pointer equality. Only makes
    /// sense for some attribute set representations, i.e. returning
    /// `false` does not mean that the two attribute sets do not have
    /// equal *content*.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Return an attribute set containing the merge of the two
    /// provided sets. Keys from the `other` set have precedence.
    pub fn update(self, other: Self) -> Self {
        // Short-circuit on some optimal cases and determine sizes without unwrapping shared maps:
        let lhs_len = self.0.len();
        let rhs_len = other.0.len();
        let lhs_bigger = match (self.0.as_ref(), other.0.as_ref()) {
            (AttrsRep::Empty, AttrsRep::Empty) => return self,
            (AttrsRep::Empty, _) => return other,
            (_, AttrsRep::Empty) => return self,
            (AttrsRep::KV { .. }, AttrsRep::KV { .. }) => return other,
            (AttrsRep::KV { .. }, _) => false,
            (_, AttrsRep::KV { .. }) => true,
            _ => lhs_len >= rhs_len,
        };

        // Fast O(|other|) bounded persistent overlay when updating a large shared `self` with a small `other`.
        if Rc::strong_count(&self.0) > 1
            && lhs_len >= OVERLAY_MIN_BASE_LEN
            && rhs_len.saturating_mul(4) <= lhs_len
            && self.0.overlay_depth() < OVERLAY_MAX_DEPTH
        {
            let (delta, delta_pos) = match Rc::try_unwrap(other.0) {
                Ok(rep) => match rep {
                    AttrsRep::KV { name, value } => {
                        let mut m =
                            FxHashMap::with_capacity_and_hasher(2, rustc_hash::FxBuildHasher);
                        m.insert(NAME.clone(), name);
                        m.insert(VALUE.clone(), value);
                        (m, None)
                    }
                    other_rep => other_rep.into_map_parts(),
                },
                Err(rc) => rc.flatten_owned(),
            };
            let mut added = 0usize;
            for k in delta.keys() {
                if !self.0.contains(k.as_bstr()) {
                    added += 1;
                }
            }
            let depth = self.0.overlay_depth() + 1;
            return AttrsRep::Overlay {
                base: self.0,
                delta,
                delta_pos,
                len: lhs_len + added,
                depth,
            }
            .into();
        }

        // Flatten overlays if we are doing a full merge.
        let lhs_rep = if matches!(self.0.as_ref(), AttrsRep::Overlay { .. }) {
            let (attrs, pos) = match Rc::try_unwrap(self.0) {
                Ok(rep) => rep.into_map_parts(),
                Err(rc) => rc.flatten_owned(),
            };
            Rc::new(AttrsRep::Map {
                attrs,
                pos,
                sorted_keys: OnceCell::new(),
            })
        } else {
            self.0
        };
        let rhs_rep = if matches!(other.0.as_ref(), AttrsRep::Overlay { .. }) {
            let (attrs, pos) = match Rc::try_unwrap(other.0) {
                Ok(rep) => rep.into_map_parts(),
                Err(rc) => rc.flatten_owned(),
            };
            Rc::new(AttrsRep::Map {
                attrs,
                pos,
                sorted_keys: OnceCell::new(),
            })
        } else {
            other.0
        };

        if matches!(rhs_rep.as_ref(), AttrsRep::KV { .. }) {
            let AttrsRep::Map {
                mut attrs, mut pos, ..
            } = Rc::unwrap_or_clone(lhs_rep)
            else {
                unreachable!();
            };
            let (name, value) = match Rc::try_unwrap(rhs_rep) {
                Ok(AttrsRep::KV { name, value }) => (name, value),
                Err(rc) => {
                    let AttrsRep::KV { name, value } = rc.as_ref() else {
                        unreachable!();
                    };
                    (name.clone(), value.clone())
                }
                _ => unreachable!(),
            };
            attrs.insert(NAME.clone(), name);
            attrs.insert(VALUE.clone(), value);
            if let Some(ref mut p) = pos {
                p.remove(NAME.as_bstr());
                p.remove(VALUE.as_bstr());
                if p.is_empty() {
                    pos = None;
                }
            }
            return AttrsRep::Map {
                attrs,
                pos,
                sorted_keys: OnceCell::new(),
            }
            .into();
        }

        if matches!(lhs_rep.as_ref(), AttrsRep::KV { .. }) {
            let AttrsRep::Map { mut attrs, pos, .. } = Rc::unwrap_or_clone(rhs_rep) else {
                unreachable!();
            };
            let (name, value) = match Rc::try_unwrap(lhs_rep) {
                Ok(AttrsRep::KV { name, value }) => (name, value),
                Err(rc) => {
                    let AttrsRep::KV { name, value } = rc.as_ref() else {
                        unreachable!();
                    };
                    (name.clone(), value.clone())
                }
                _ => unreachable!(),
            };
            match attrs.entry(NAME.clone()) {
                hash_map::Entry::Vacant(e) => {
                    e.insert(name);
                }
                hash_map::Entry::Occupied(_) => { /* name from `m` has precedence */ }
            }
            match attrs.entry(VALUE.clone()) {
                hash_map::Entry::Vacant(e) => {
                    e.insert(value);
                }
                hash_map::Entry::Occupied(_) => { /* value from `m` has precedence */ }
            }
            return AttrsRep::Map {
                attrs,
                pos,
                sorted_keys: OnceCell::new(),
            }
            .into();
        }

        // Plain merge of maps: only unwrap/clone the larger map and borrow the smaller map when shared.
        if lhs_bigger {
            let AttrsRep::Map {
                attrs: mut m1,
                pos: p1,
                ..
            } = Rc::unwrap_or_clone(lhs_rep)
            else {
                unreachable!();
            };
            match Rc::try_unwrap(rhs_rep) {
                Ok(AttrsRep::Map {
                    attrs: m2,
                    pos: p2,
                    ..
                }) => {
                    let pos = match (p1, p2) {
                        (None, None) => None,
                        (None, Some(p2)) => Some(p2),
                        (Some(mut p1), p2_opt) => {
                            for key in m2.keys() {
                                p1.remove(key);
                            }
                            if let Some(p2) = p2_opt {
                                p1.extend(*p2);
                            }
                            (!p1.is_empty()).then_some(p1)
                        }
                    };
                    m1.extend(m2);
                    AttrsRep::Map {
                        attrs: m1,
                        pos,
                        sorted_keys: OnceCell::new(),
                    }
                    .into()
                }
                Err(rc2) => {
                    let AttrsRep::Map {
                        attrs: m2,
                        pos: p2,
                        ..
                    } = rc2.as_ref()
                    else {
                        unreachable!();
                    };
                    let pos = match (p1, p2) {
                        (None, None) => None,
                        (None, Some(p2)) => Some(p2.clone()),
                        (Some(mut p1), p2_opt) => {
                            for key in m2.keys() {
                                p1.remove(key);
                            }
                            if let Some(p2) = p2_opt {
                                p1.extend(p2.iter().map(|(k, &v)| (k.clone(), v)));
                            }
                            (!p1.is_empty()).then_some(p1)
                        }
                    };
                    m1.extend(m2.iter().map(|(k, v)| (k.clone(), v.clone())));
                    AttrsRep::Map {
                        attrs: m1,
                        pos,
                        sorted_keys: OnceCell::new(),
                    }
                    .into()
                }
                _ => unreachable!(),
            }
        } else {
            let AttrsRep::Map {
                attrs: mut m2,
                pos: p2,
                ..
            } = Rc::unwrap_or_clone(rhs_rep)
            else {
                unreachable!();
            };
            match Rc::try_unwrap(lhs_rep) {
                Ok(AttrsRep::Map {
                    attrs: m1,
                    pos: p1,
                    ..
                }) => {
                    let pos = match (p1, p2) {
                        (None, p2_opt) => p2_opt,
                        (Some(p1), p2_opt) => {
                            let mut p2 = p2_opt.unwrap_or_default();
                            for (key, span) in *p1 {
                                if !m2.contains_key(&key) {
                                    p2.insert(key, span);
                                }
                            }
                            (!p2.is_empty()).then_some(p2)
                        }
                    };
                    for (key, val) in m1 {
                        m2.entry(key).or_insert(val);
                    }
                    AttrsRep::Map {
                        attrs: m2,
                        pos,
                        sorted_keys: OnceCell::new(),
                    }
                    .into()
                }
                Err(rc1) => {
                    let AttrsRep::Map {
                        attrs: m1,
                        pos: p1,
                        ..
                    } = rc1.as_ref()
                    else {
                        unreachable!();
                    };
                    let pos = match (p1, p2) {
                        (None, p2_opt) => p2_opt,
                        (Some(p1), p2_opt) => {
                            let mut p2 = p2_opt.unwrap_or_default();
                            for (key, &span) in p1.iter() {
                                if !m2.contains_key(key) {
                                    p2.insert(key.clone(), span);
                                }
                            }
                            (!p2.is_empty()).then_some(p2)
                        }
                    };
                    for (key, val) in m1 {
                        if !m2.contains_key(key) {
                            m2.insert(key.clone(), val.clone());
                        }
                    }
                    AttrsRep::Map {
                        attrs: m2,
                        pos,
                        sorted_keys: OnceCell::new(),
                    }
                    .into()
                }
                _ => unreachable!(),
            }
        }
    }

    /// Return the number of key-value entries in an attrset.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.len() == 0
    }

    /// Select a value from an attribute set by key.
    pub fn select<K>(&self, key: &K) -> Option<&Value>
    where
        K: Borrow<BStr> + ?Sized,
    {
        self.0.select(key.borrow())
    }

    /// Select a required value from an attribute set by key, return
    /// an `AttributeNotFound` error if it is missing.
    pub fn select_required<K>(&self, key: &K) -> Result<&Value, ErrorKind>
    where
        K: Borrow<BStr> + ?Sized,
    {
        self.select(key)
            .ok_or_else(|| ErrorKind::AttributeNotFound {
                name: key.borrow().to_string(),
            })
    }

    pub fn contains<'a, K: 'a>(&self, key: K) -> bool
    where
        &'a BStr: From<K>,
    {
        self.0.contains(key.into())
    }

    /// Construct an iterator over all the key-value pairs in the attribute set.
    #[allow(clippy::needless_lifetimes)]
    pub fn iter<'a>(&'a self) -> Iter<KeyValue<'a>> {
        Iter(match self.0.as_ref() {
            AttrsRep::Map { attrs, .. } => KeyValue::Map(attrs.iter()),
            AttrsRep::Overlay { .. } => KeyValue::Sorted(self.0.collect_refs().into_iter()),
            AttrsRep::Empty => KeyValue::Empty,

            AttrsRep::KV { name, value } => KeyValue::KV {
                name,
                value,
                at: IterKV::default(),
            },
        })
    }

    /// Same as iter(), but marks call sites which rely on the
    /// iteration being lexicographic.
    pub fn iter_sorted(&self) -> Iter<KeyValue<'_>> {
        Iter(match self.0.as_ref() {
            AttrsRep::Empty => KeyValue::Empty,
            AttrsRep::Map {
                attrs, sorted_keys, ..
            } => {
                let keys = sorted_keys.get_or_init(|| {
                    let mut ks: Vec<NixString> = attrs.keys().cloned().collect();
                    ks.sort_unstable();
                    ks.into_boxed_slice()
                });
                let sorted: Vec<(&NixString, &Value)> =
                    keys.iter().filter_map(|k| attrs.get_key_value(k)).collect();
                KeyValue::Sorted(sorted.into_iter())
            }
            AttrsRep::Overlay { .. } => {
                let mut pairs = self.0.collect_refs();
                pairs.sort_unstable_by_key(|(k, _)| *k);
                KeyValue::Sorted(pairs.into_iter())
            }
            AttrsRep::KV { name, value } => KeyValue::KV {
                name,
                value,
                at: IterKV::default(),
            },
        })
    }

    /// Same as [IntoIterator::into_iter], but marks call sites which rely on the
    /// iteration being lexicographic.
    pub fn into_iter_sorted(self) -> OwnedAttrsIterator {
        let iter = match Rc::<AttrsRep>::try_unwrap(self.0) {
            Ok(attrs) => match attrs {
                AttrsRep::Empty => IntoIterRepr::Empty,
                AttrsRep::Map { attrs, .. } => {
                    IntoIterRepr::Finite(attrs.into_iter().sorted_by(|(a, _), (b, _)| a.cmp(b)))
                }
                AttrsRep::Overlay { .. } => {
                    let (attrs, _) = attrs.into_map_parts();
                    IntoIterRepr::Finite(attrs.into_iter().sorted_by(|(a, _), (b, _)| a.cmp(b)))
                }
                AttrsRep::KV { name, value } => IntoIterRepr::Finite(
                    vec![(NAME.clone(), name), (VALUE.clone(), value)].into_iter(),
                ),
            },
            Err(rc) => match rc.as_ref() {
                AttrsRep::Empty => IntoIterRepr::Empty,
                AttrsRep::Map { attrs, .. } => IntoIterRepr::Finite(
                    attrs
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .sorted_by(|(a, _), (b, _)| a.cmp(b)),
                ),
                AttrsRep::Overlay { .. } => {
                    let mut pairs: Vec<(NixString, Value)> = rc
                        .collect_refs()
                        .into_iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    pairs.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
                    IntoIterRepr::Finite(pairs.into_iter())
                }
                AttrsRep::KV { name, value } => IntoIterRepr::Finite(
                    vec![(NAME.clone(), name.clone()), (VALUE.clone(), value.clone())].into_iter(),
                ),
            },
        };
        OwnedAttrsIterator(iter)
    }

    /// Construct an iterator over all the keys of the attribute set
    pub fn keys(&self) -> Keys<'_> {
        Keys(match self.0.as_ref() {
            AttrsRep::Empty => KeysInner::Empty,
            AttrsRep::KV { .. } => KeysInner::KV(IterKV::default()),
            AttrsRep::Map { attrs, .. } => KeysInner::Map(attrs.keys()),
            AttrsRep::Overlay { .. } => {
                let ks: Vec<&NixString> = self.0.collect_refs().into_iter().map(|(k, _)| k).collect();
                KeysInner::Sorted(ks.into_iter())
            }
        })
    }

    /// Same as [Self::keys], but marks call sites which rely on the
    /// iteration being lexicographic.
    pub fn keys_sorted(&self) -> Keys<'_> {
        Keys(match self.0.as_ref() {
            AttrsRep::Map {
                attrs, sorted_keys, ..
            } => {
                let keys = sorted_keys.get_or_init(|| {
                    let mut ks: Vec<NixString> = attrs.keys().cloned().collect();
                    ks.sort_unstable();
                    ks.into_boxed_slice()
                });
                let ks: Vec<&NixString> = keys.iter().collect();
                KeysInner::Sorted(ks.into_iter())
            }
            AttrsRep::Overlay { .. } => {
                let mut ks: Vec<&NixString> =
                    self.0.collect_refs().into_iter().map(|(k, _)| k).collect();
                ks.sort_unstable();
                KeysInner::Sorted(ks.into_iter())
            }
            AttrsRep::Empty => KeysInner::Empty,
            AttrsRep::KV { .. } => KeysInner::KV(IterKV::default()),
        })
    }

    /// Implement construction logic of an attribute set, to encapsulate
    /// logic about attribute set optimisations inside of this module.
    pub fn construct(
        count: usize,
        mut stack_slice: Vec<Value>,
        spans: &[Span],
    ) -> Result<Result<Self, CatchableErrorKind>, ErrorKind> {
        debug_assert!(
            stack_slice.len() == count * 2,
            "construct_attrs called with count == {}, but slice.len() == {}",
            count,
            stack_slice.len(),
        );
        debug_assert!(
            spans.len() == count || spans.is_empty(),
            "construct_attrs called with count == {}, but spans.len() == {}",
            count,
            spans.len(),
        );

        // Optimisation: Empty attribute set
        if count == 0 {
            return Ok(Ok(AttrsRep::Empty.into()));
        }

        // Optimisation: KV pattern
        if count == 2
            && let Some(kv) = attempt_optimise_kv(&mut stack_slice)
        {
            return Ok(Ok(kv));
        }

        let mut attrs_map = FxHashMap::with_capacity_and_hasher(count, rustc_hash::FxBuildHasher);
        let mut attrs_pos =
            FxHashMap::with_capacity_and_hasher(spans.len(), rustc_hash::FxBuildHasher);
        let mut spans = spans.iter().rev().copied();

        for _ in 0..count {
            let value = stack_slice.pop().unwrap();
            let key = stack_slice.pop().unwrap();
            let span = spans.next();

            match key {
                Value::String(ks) => set_attr(&mut attrs_map, ks, value, &mut attrs_pos, span)?,

                Value::Null => {
                    // This is in fact valid, but leads to the value
                    // being ignored and nothing being set, i.e. `{
                    // ${null} = 1; } => { }`.
                    continue;
                }

                Value::Catchable(err) => return Ok(Err(*err)),

                other => return Err(ErrorKind::InvalidAttributeName(other)),
            }
        }

        Ok(Ok(AttrsRep::Map {
            attrs: attrs_map,
            pos: if attrs_pos.is_empty() {
                None
            } else {
                Some(Box::new(attrs_pos))
            },
            sorted_keys: OnceCell::new(),
        }
        .into()))
    }

    /// Construct an optimized "KV"-style attribute set given the value for the
    /// `"name"` key, and the value for the `"value"` key
    pub(crate) fn from_kv(name: Value, value: Value) -> Self {
        AttrsRep::KV { name, value }.into()
    }

    /// Calculate the intersection of the attribute sets.
    /// The right side value and source position are used when the keys match.
    pub(crate) fn intersect(&self, other: &Self) -> NixAttrs {
        if self.is_empty() || other.is_empty() {
            return AttrsRep::Empty.into();
        }
        match (self.0.as_ref(), other.0.as_ref()) {
            (AttrsRep::KV { .. }, AttrsRep::KV { .. }) => other.clone(),
            _ => {
                let mut out = FxHashMap::with_capacity_and_hasher(
                    std::cmp::min(self.len(), other.len()),
                    rustc_hash::FxBuildHasher,
                );
                let mut out_pos = FxHashMap::default();
                if self.len() < other.len() {
                    for key in self.keys() {
                        if let Some(val) = other.select(key) {
                            out.insert(key.clone(), val.clone());
                            if let Some(span) = other.get_attr_pos(key) {
                                out_pos.insert(key.clone(), span);
                            }
                        }
                    }
                } else {
                    for (key, val) in other.iter() {
                        if self.0.contains(key.as_bstr()) {
                            out.insert(key.clone(), val.clone());
                            if let Some(span) = other.get_attr_pos(key) {
                                out_pos.insert(key.clone(), span);
                            }
                        }
                    }
                }
                if out.is_empty() {
                    NixAttrs::empty()
                } else {
                    AttrsRep::Map {
                        attrs: out,
                        pos: (!out_pos.is_empty()).then(|| Box::new(out_pos)),
                        sorted_keys: OnceCell::new(),
                    }
                    .into()
                }
            }
        }
    }

    /// Return a copy of this attribute set without `keys`, preserving source positions of
    /// surviving attributes.
    pub fn remove_attrs(&self, keys: &FxHashSet<NixString>) -> Self {
        match self.0.as_ref() {
            AttrsRep::Empty => NixAttrs::empty(),
            AttrsRep::KV { name, value } => {
                let keep_name = !keys.contains(NAME.as_bstr());
                let keep_value = !keys.contains(VALUE.as_bstr());
                match (keep_name, keep_value) {
                    (false, false) => NixAttrs::empty(),
                    (true, true) => self.clone(),
                    (true, false) => {
                        let mut out =
                            FxHashMap::with_capacity_and_hasher(1, rustc_hash::FxBuildHasher);
                        out.insert(NAME.clone(), name.clone());
                        AttrsRep::Map {
                            attrs: out,
                            pos: None,
                            sorted_keys: OnceCell::new(),
                        }
                        .into()
                    }
                    (false, true) => {
                        let mut out =
                            FxHashMap::with_capacity_and_hasher(1, rustc_hash::FxBuildHasher);
                        out.insert(VALUE.clone(), value.clone());
                        AttrsRep::Map {
                            attrs: out,
                            pos: None,
                            sorted_keys: OnceCell::new(),
                        }
                        .into()
                    }
                }
            }
            AttrsRep::Map { attrs, pos, .. } => {
                let mut out =
                    FxHashMap::with_capacity_and_hasher(attrs.len(), rustc_hash::FxBuildHasher);
                for (k, v) in attrs {
                    if !keys.contains(k) {
                        out.insert(k.clone(), v.clone());
                    }
                }
                if out.is_empty() {
                    return NixAttrs::empty();
                }
                let out_pos = pos.as_ref().and_then(|p| {
                    let mut op = FxHashMap::with_capacity_and_hasher(
                        std::cmp::min(p.len(), out.len()),
                        rustc_hash::FxBuildHasher,
                    );
                    for (k, &span) in p.iter() {
                        if !keys.contains(k) {
                            op.insert(k.clone(), span);
                        }
                    }
                    (!op.is_empty()).then(|| Box::new(op))
                });
                AttrsRep::Map {
                    attrs: out,
                    pos: out_pos,
                    sorted_keys: OnceCell::new(),
                }
                .into()
            }
            AttrsRep::Overlay { .. } => {
                let (mut attrs, mut pos) = self.0.flatten_owned();
                for k in keys {
                    attrs.remove(k);
                    if let Some(ref mut p) = pos {
                        p.remove(k);
                    }
                }
                if attrs.is_empty() {
                    return NixAttrs::empty();
                }
                AttrsRep::Map {
                    attrs,
                    pos: pos.filter(|p| !p.is_empty()),
                    sorted_keys: OnceCell::new(),
                }
                .into()
            }
        }
    }

    /// Returns whether this attr set is a derivation.
    pub fn is_derivation(&self) -> bool {
        let Some(Value::String(kind)) = self.select("type") else {
            return false;
        };
        *kind == "derivation"
    }

    pub fn get_attr_pos<K>(&self, key: &K) -> Option<Span>
    where
        K: Borrow<BStr> + ?Sized,
    {
        self.0.get_attr_pos(key.borrow())
    }
}

impl IntoIterator for NixAttrs {
    type Item = (NixString, Value);
    type IntoIter = OwnedAttrsIterator;

    fn into_iter(self) -> Self::IntoIter {
        match Rc::unwrap_or_clone(self.0) {
            AttrsRep::Empty => OwnedAttrsIterator(IntoIterRepr::Empty),
            AttrsRep::KV { name, value } => OwnedAttrsIterator(IntoIterRepr::Finite(
                vec![(NAME.clone(), name), (VALUE.clone(), value)].into_iter(),
            )),
            AttrsRep::Map { attrs, .. } => OwnedAttrsIterator(IntoIterRepr::Map(attrs.into_iter())),
            other @ AttrsRep::Overlay { .. } => {
                OwnedAttrsIterator(IntoIterRepr::Map(other.into_map_parts().0.into_iter()))
            }
        }
    }
}

/// In Nix, name/value attribute pairs are frequently constructed from
/// literals. This particular case should avoid allocation of a map,
/// additional heap values etc. and use the optimised `KV` variant
/// instead.
///
/// ```norust
/// `slice` is the top of the stack from which the attrset is being
/// constructed, e.g.
///
///   slice: [ "value" 5 "name" "foo" ]
///   index:   0       1 2      3
///   stack:   3       2 1      0
/// ```
fn attempt_optimise_kv(slice: &mut [Value]) -> Option<NixAttrs> {
    let (name_idx, value_idx) = {
        match (&slice[2], &slice[0]) {
            (Value::String(s1), Value::String(s2)) if (*s1 == *NAME && *s2 == *VALUE) => (3, 1),
            (Value::String(s1), Value::String(s2)) if (*s1 == *VALUE && *s2 == *NAME) => (1, 3),

            // Technically this branch lets type errors pass,
            // but they will be caught during normal attribute
            // set construction instead.
            _ => return None,
        }
    };

    Some(NixAttrs::from_kv(
        slice[name_idx].clone(),
        slice[value_idx].clone(),
    ))
}

/// Set an attribute on an in-construction attribute set, while
/// checking against duplicate keys.
fn set_attr(
    map: &mut FxHashMap<NixString, Value>,
    key: NixString,
    value: Value,
    pos: &mut FxHashMap<NixString, Span>,
    span: Option<Span>,
) -> Result<(), ErrorKind> {
    match map.entry(key) {
        hash_map::Entry::Occupied(entry) => Err(ErrorKind::DuplicateAttrsKey {
            key: entry.key().to_string(),
        }),

        hash_map::Entry::Vacant(entry) => {
            if let Some(span) = span {
                pos.insert(entry.key().clone(), span);
            }
            entry.insert(value);
            Ok(())
        }
    }
}

/// Internal helper type to track the iteration status of an iterator
/// over the name/value representation.
#[derive(Debug, Default)]
pub enum IterKV {
    #[default]
    Name,
    Value,
    Done,
}

impl IterKV {
    fn next(&mut self) {
        match *self {
            Self::Name => *self = Self::Value,
            Self::Value => *self = Self::Done,
            Self::Done => {}
        }
    }
}

/// Iterator representation over the keys *and* values of an attribute
/// set.
pub enum KeyValue<'a> {
    Empty,

    KV {
        name: &'a Value,
        value: &'a Value,
        at: IterKV,
    },

    Map(hash_map::Iter<'a, NixString, Value>),

    Sorted(std::vec::IntoIter<(&'a NixString, &'a Value)>),
}

/// Iterator over a Nix attribute set.
// This wrapper type exists to make the inner "raw" iterator
// inaccessible.
#[repr(transparent)]
pub struct Iter<T>(T);

impl<'a> Iterator for Iter<KeyValue<'a>> {
    type Item = (&'a NixString, &'a Value);

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            KeyValue::Map(inner) => inner.next(),
            KeyValue::Empty => None,
            KeyValue::KV { name, value, at } => match at {
                IterKV::Name => {
                    at.next();
                    Some((&NAME, name))
                }

                IterKV::Value => {
                    at.next();
                    Some((&VALUE, value))
                }

                IterKV::Done => None,
            },
            KeyValue::Sorted(inner) => inner.next(),
        }
    }
}

impl ExactSizeIterator for Iter<KeyValue<'_>> {
    fn len(&self) -> usize {
        match &self.0 {
            KeyValue::Empty => 0,
            KeyValue::KV { .. } => 2,
            KeyValue::Map(inner) => inner.len(),
            KeyValue::Sorted(inner) => inner.len(),
        }
    }
}

enum KeysInner<'a> {
    Empty,
    KV(IterKV),
    Map(hash_map::Keys<'a, NixString, Value>),
    Sorted(std::vec::IntoIter<&'a NixString>),
}

pub struct Keys<'a>(KeysInner<'a>);

impl<'a> Iterator for Keys<'a> {
    type Item = &'a NixString;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            KeysInner::Empty => None,
            KeysInner::KV(at @ IterKV::Name) => {
                at.next();
                Some(&NAME)
            }
            KeysInner::KV(at @ IterKV::Value) => {
                at.next();
                Some(&VALUE)
            }
            KeysInner::KV(IterKV::Done) => None,
            KeysInner::Map(m) => m.next(),
            KeysInner::Sorted(v) => v.next(),
        }
    }
}

impl<'a> IntoIterator for &'a NixAttrs {
    type Item = (&'a NixString, &'a Value);

    type IntoIter = Iter<KeyValue<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl ExactSizeIterator for Keys<'_> {
    fn len(&self) -> usize {
        match &self.0 {
            KeysInner::Empty => 0,
            KeysInner::KV(_) => 2,
            KeysInner::Map(m) => m.len(),
            KeysInner::Sorted(v) => v.len(),
        }
    }
}

/// Internal representation of an owning attrset iterator
pub enum IntoIterRepr {
    Empty,
    Finite(std::vec::IntoIter<(NixString, Value)>),
    Map(hash_map::IntoIter<NixString, Value>),
}

/// Wrapper type which hides the internal implementation details from
/// users.
#[repr(transparent)]
pub struct OwnedAttrsIterator(IntoIterRepr);

impl Iterator for OwnedAttrsIterator {
    type Item = (NixString, Value);

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IntoIterRepr::Empty => None,
            IntoIterRepr::Finite(inner) => inner.next(),
            IntoIterRepr::Map(m) => m.next(),
        }
    }
}

impl ExactSizeIterator for OwnedAttrsIterator {
    fn len(&self) -> usize {
        match &self.0 {
            IntoIterRepr::Empty => 0,
            IntoIterRepr::Finite(inner) => inner.len(),
            IntoIterRepr::Map(inner) => inner.len(),
        }
    }
}

impl DoubleEndedIterator for OwnedAttrsIterator {
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IntoIterRepr::Empty => None,
            IntoIterRepr::Finite(inner) => inner.next_back(),
            // hashmaps have arbitary iteration order, so reversing it would not make a difference
            IntoIterRepr::Map(inner) => inner.next(),
        }
    }
}
