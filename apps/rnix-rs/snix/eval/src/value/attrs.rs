//! This module implements Nix attribute sets. They have flexible
//! backing implementations, as they are used in very versatile
//! use-cases that are all exposed the same way in the language
//! surface.
//!
//! Due to this, construction and management of attribute sets has
//! some peculiarities that are encapsulated within this module.
use std::borrow::Borrow;
use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::iter::FromIterator;
use std::rc::Rc;
use std::sync::LazyLock;

use bstr::{BStr, ByteSlice};
use codemap::Span;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde::Deserialize;
use serde::de::{Deserializer, Error, Visitor};

use super::TotalDisplay;
use super::Value;
use super::string::NixString;
use super::thunk::ThunkSet;
use crate::CatchableErrorKind;
use crate::errors::ErrorKind;

static NAME: LazyLock<NixString> = LazyLock::new(|| NixString::new_immortal(b"name"));
static VALUE: LazyLock<NixString> = LazyLock::new(|| NixString::new_immortal(b"value"));

thread_local! {
    static EMPTY_ATTRS: Rc<AttrsRep> = Rc::new(AttrsRep::Empty);
}

#[cfg(test)]
mod tests;

const SORTED_ATTRS_MAX: usize = 64;
const LINEAR_SCAN_MAX: usize = 12;
const OVERLAY_MIN_BASE_LEN: usize = 17;
const OVERLAY_MAX_DEPTH: u8 = 12;

#[inline]
pub(crate) fn fxhash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = FxHasher::default();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Compact source-span table aligned with a sorted `entries` slice.
#[derive(Clone, Debug)]
pub(crate) enum SortedPos {
    All(Box<[Span]>),
    Sparse(Box<[Option<Span>]>),
}

impl SortedPos {
    #[inline]
    fn get(&self, idx: usize) -> Option<Span> {
        match self {
            SortedPos::All(spans) => spans.get(idx).copied(),
            SortedPos::Sparse(spans) => spans.get(idx).copied().flatten(),
        }
    }

    fn from_opts(spans: Vec<Option<Span>>) -> Option<Self> {
        let mut count_some = 0usize;
        for s in &spans {
            if s.is_some() {
                count_some += 1;
            }
        }
        if count_some == 0 {
            None
        } else if count_some == spans.len() {
            Some(SortedPos::All(
                spans
                    .into_iter()
                    .map(|s| s.unwrap())
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            ))
        } else {
            Some(SortedPos::Sparse(spans.into_boxed_slice()))
        }
    }

    fn filter_by_indices(&self, indices: &[usize]) -> Option<Self> {
        let mut out = Vec::with_capacity(indices.len());
        for &i in indices {
            out.push(self.get(i));
        }
        Self::from_opts(out)
    }
}

/// Compact power-of-two open-addressed index storing `entry_idx + 1` (`0` = empty).
#[derive(Debug)]
pub(super) struct AttrHashIndex {
    slots: Box<[u32]>,
}

impl AttrHashIndex {
    fn build(entries: &[(NixString, Value)]) -> Self {
        let cap = ((entries.len().saturating_mul(10) / 6).max(16)).next_power_of_two();
        let mask = cap - 1;
        let mut slots = vec![0u32; cap].into_boxed_slice();
        for (i, (k, _)) in entries.iter().enumerate() {
            let mut slot = (fxhash_bytes(k.as_bytes()) as usize) & mask;
            while slots[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            slots[slot] = (i + 1) as u32;
        }
        Self { slots }
    }

    #[inline]
    fn find(&self, entries: &[(NixString, Value)], key: &BStr) -> Option<usize> {
        self.find_with_hash(entries, key, fxhash_bytes(key.as_ref()))
    }

    #[inline]
    fn find_with_hash(&self, entries: &[(NixString, Value)], key: &BStr, hash: u64) -> Option<usize> {
        let mask = self.slots.len() - 1;
        let mut slot = (hash as usize) & mask;
        loop {
            let raw = self.slots[slot];
            if raw == 0 {
                return None;
            }
            let idx = (raw - 1) as usize;
            if entries[idx].0.as_bstr() == key {
                return Some(idx);
            }
            slot = (slot + 1) & mask;
        }
    }
}

#[derive(Debug)]
pub(super) struct IndexedAttrs {
    pub(super) entries: Box<[(NixString, Value)]>,
    pub(super) pos: Option<SortedPos>,
    pub(super) index: OnceCell<AttrHashIndex>,
}

impl Clone for IndexedAttrs {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            pos: self.pos.clone(),
            index: OnceCell::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct OverlayAttrs {
    pub(super) base: Rc<AttrsRep>,
    pub(super) delta: Rc<AttrsRep>,
    pub(super) len: usize,
    pub(super) depth: u8,
}

#[derive(Debug, Default)]
pub(super) enum AttrsRep {
    #[default]
    Empty,

    /// Compact sorted slice representation for `1..=SORTED_ATTRS_MAX` attributes.
    Sorted {
        entries: Box<[(NixString, Value)]>,
        pos: Option<SortedPos>,
    },

    /// Sorted slice with a lazily built compact `u32` open-addressed hash index (`> SORTED_ATTRS_MAX`).
    Indexed(Box<IndexedAttrs>),

    /// Zero-copy persistent overlay representing `base // delta`.
    Overlay(Box<OverlayAttrs>),

    /// Warning: this represents a **two**-attribute attrset, with
    /// attribute names "name" and "value", like `{name="foo";
    /// value="bar";}`, *not* `{foo="bar";}`!
    KV { name: Value, value: Value },
}

impl Clone for AttrsRep {
    fn clone(&self) -> Self {
        match self {
            AttrsRep::Empty => AttrsRep::Empty,
            AttrsRep::Sorted { entries, pos } => AttrsRep::Sorted {
                entries: entries.clone(),
                pos: pos.clone(),
            },
            AttrsRep::Indexed(m) => AttrsRep::Indexed(m.clone()),
            AttrsRep::Overlay(ov) => AttrsRep::Overlay(ov.clone()),
            AttrsRep::KV { name, value } => AttrsRep::KV {
                name: name.clone(),
                value: value.clone(),
            },
        }
    }
}

#[inline]
fn find_in_sorted(entries: &[(NixString, Value)], key: &BStr) -> Option<usize> {
    if entries.len() <= LINEAR_SCAN_MAX {
        entries.iter().position(|(k, _)| k.as_bstr() == key)
    } else {
        entries
            .binary_search_by(|(k, _)| k.as_bstr().cmp(key))
            .ok()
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
                AttrsRep::Sorted { entries, .. } => {
                    let idx = find_in_sorted(entries, key)?;
                    return Some(&entries[idx].1);
                }
                AttrsRep::Indexed(m) => {
                    let idx = m
                        .index
                        .get_or_init(|| AttrHashIndex::build(&m.entries))
                        .find(&m.entries, key)?;
                    return Some(&m.entries[idx].1);
                }
                AttrsRep::Overlay(ov) => {
                    if let Some(val) = ov.delta.select(key) {
                        return Some(val);
                    }
                    cur = ov.base.as_ref();
                }
            }
        }
    }

    #[inline]
    fn select_cached(
        &self,
        key: &NixString,
        key_hash: u64,
        hint: &std::cell::Cell<u32>,
    ) -> Option<&Value> {
        let key_bstr = key.as_bstr();
        let mut cur = self;
        loop {
            match cur {
                AttrsRep::Empty => return None,
                AttrsRep::KV { name, value } => {
                    return match &**key_bstr {
                        b"name" => Some(name),
                        b"value" => Some(value),
                        _ => None,
                    };
                }
                AttrsRep::Sorted { entries, .. } => {
                    let h = hint.get() as usize;
                    if let Some((k, v)) = entries.get(h)
                        && (k.ptr_eq(key) || k.as_bstr() == key_bstr)
                    {
                        return Some(v);
                    }
                    let idx = find_in_sorted(entries, key_bstr)?;
                    hint.set(idx as u32);
                    return Some(&entries[idx].1);
                }
                AttrsRep::Indexed(m) => {
                    let h = hint.get() as usize;
                    if let Some((k, v)) = m.entries.get(h)
                        && (k.ptr_eq(key) || k.as_bstr() == key_bstr)
                    {
                        return Some(v);
                    }
                    let idx = m
                        .index
                        .get_or_init(|| AttrHashIndex::build(&m.entries))
                        .find_with_hash(&m.entries, key_bstr, key_hash)?;
                    hint.set(idx as u32);
                    return Some(&m.entries[idx].1);
                }
                AttrsRep::Overlay(ov) => {
                    if let Some(val) = ov.delta.select(key_bstr) {
                        return Some(val);
                    }
                    cur = ov.base.as_ref();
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
                AttrsRep::Sorted { entries, .. } => return find_in_sorted(entries, key).is_some(),
                AttrsRep::Indexed(m) => {
                    return m
                        .index
                        .get_or_init(|| AttrHashIndex::build(&m.entries))
                        .find(&m.entries, key)
                        .is_some();
                }
                AttrsRep::Overlay(ov) => {
                    if ov.delta.contains(key) {
                        return true;
                    }
                    cur = ov.base.as_ref();
                }
            }
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            AttrsRep::Empty => 0,
            AttrsRep::Sorted { entries, .. } => entries.len(),
            AttrsRep::Indexed(m) => m.entries.len(),
            AttrsRep::Overlay(ov) => ov.len,
            AttrsRep::KV { .. } => 2,
        }
    }

    #[inline]
    fn overlay_depth(&self) -> u8 {
        match self {
            AttrsRep::Overlay(ov) => ov.depth,
            _ => 0,
        }
    }

    fn get_attr_pos(&self, key: &BStr) -> Option<Span> {
        let mut cur = self;
        loop {
            match cur {
                AttrsRep::Sorted { entries, pos } => {
                    let spans = pos.as_ref()?;
                    let idx = find_in_sorted(entries, key)?;
                    return spans.get(idx);
                }
                AttrsRep::Indexed(m) => {
                    let spans = m.pos.as_ref()?;
                    let idx = m
                        .index
                        .get_or_init(|| AttrHashIndex::build(&m.entries))
                        .find(&m.entries, key)?;
                    return spans.get(idx);
                }
                AttrsRep::Overlay(ov) => {
                    // Crucial: if `delta` contains `key` without a span, we MUST return `None`
                    // rather than falling through to `base`.
                    if ov.delta.contains(key) {
                        return ov.delta.get_attr_pos(key);
                    }
                    cur = ov.base.as_ref();
                }
                AttrsRep::Empty | AttrsRep::KV { .. } => return None,
            }
        }
    }

    fn collect_refs<'a>(&'a self, out: &mut Vec<(&'a NixString, &'a Value)>, seen: &mut FxHashSet<&'a NixString>) {
        match self {
            AttrsRep::Empty => {}
            AttrsRep::KV { name, value } => {
                if seen.insert(&*NAME) {
                    out.push((&*NAME, name));
                }
                if seen.insert(&*VALUE) {
                    out.push((&*VALUE, value));
                }
            }
            AttrsRep::Sorted { entries, .. } => {
                for (k, v) in entries.iter() {
                    if seen.insert(k) {
                        out.push((k, v));
                    }
                }
            }
            AttrsRep::Indexed(m) => {
                for (k, v) in m.entries.iter() {
                    if seen.insert(k) {
                        out.push((k, v));
                    }
                }
            }
            AttrsRep::Overlay(ov) => {
                ov.delta.collect_refs(out, seen);
                ov.base.collect_refs(out, seen);
            }
        }
    }

    fn collect_overlay_layers<'a>(&'a self, layers: &mut Vec<&'a AttrsRep>) {
        match self {
            AttrsRep::Overlay(ov) => {
                ov.base.collect_overlay_layers(layers);
                ov.delta.collect_overlay_layers(layers);
            }
            other => layers.push(other),
        }
    }

    fn flatten_sorted(&self) -> (Vec<(NixString, Value)>, Option<SortedPos>) {
        match self {
            AttrsRep::Empty => (Vec::new(), None),
            AttrsRep::KV { name, value } => (
                vec![(NAME.clone(), name.clone()), (VALUE.clone(), value.clone())],
                None,
            ),
            AttrsRep::Sorted { entries, pos } => (entries.to_vec(), pos.clone()),
            AttrsRep::Indexed(m) => (m.entries.to_vec(), m.pos.clone()),
            AttrsRep::Overlay(_) => {
                let mut layers = Vec::new();
                self.collect_overlay_layers(&mut layers);
                let mut map: FxHashMap<NixString, (Value, Option<Span>)> =
                    FxHashMap::with_capacity_and_hasher(self.len(), rustc_hash::FxBuildHasher);
                let mut any_pos = false;
                for layer in layers {
                    match layer {
                        AttrsRep::Empty => {}
                        AttrsRep::KV { name, value } => {
                            map.insert(NAME.clone(), (name.clone(), None));
                            map.insert(VALUE.clone(), (value.clone(), None));
                        }
                        AttrsRep::Sorted { entries, pos } => {
                            if let Some(p) = pos {
                                for (i, (k, v)) in entries.iter().enumerate() {
                                    let sp = p.get(i);
                                    if sp.is_some() {
                                        any_pos = true;
                                    }
                                    map.insert(k.clone(), (v.clone(), sp));
                                }
                            } else {
                                for (k, v) in entries.iter() {
                                    map.insert(k.clone(), (v.clone(), None));
                                }
                            }
                        }
                        AttrsRep::Indexed(m) => {
                            if let Some(p) = &m.pos {
                                for (i, (k, v)) in m.entries.iter().enumerate() {
                                    let sp = p.get(i);
                                    if sp.is_some() {
                                        any_pos = true;
                                    }
                                    map.insert(k.clone(), (v.clone(), sp));
                                }
                            } else {
                                for (k, v) in m.entries.iter() {
                                    map.insert(k.clone(), (v.clone(), None));
                                }
                            }
                        }
                        AttrsRep::Overlay(_) => unreachable!(),
                    }
                }
                let mut items: Vec<(NixString, Value, Option<Span>)> =
                    map.into_iter().map(|(k, (v, sp))| (k, v, sp)).collect();
                items.sort_unstable_by(|(a, _, _), (b, _, _)| a.cmp(b));
                if any_pos {
                    let mut entries = Vec::with_capacity(items.len());
                    let mut pos = Vec::with_capacity(items.len());
                    for (k, v, sp) in items {
                        entries.push((k, v));
                        pos.push(sp);
                    }
                    (entries, SortedPos::from_opts(pos))
                } else {
                    let entries = items.into_iter().map(|(k, v, _)| (k, v)).collect();
                    (entries, None)
                }
            }
        }
    }

    fn into_sorted_parts(self) -> (Vec<(NixString, Value)>, Option<SortedPos>) {
        match self {
            AttrsRep::Empty => (Vec::new(), None),
            AttrsRep::KV { name, value } => (
                vec![(NAME.clone(), name), (VALUE.clone(), value)],
                None,
            ),
            AttrsRep::Sorted { entries, pos } => (entries.into_vec(), pos),
            AttrsRep::Indexed(m) => (m.entries.into_vec(), m.pos),
            other @ AttrsRep::Overlay(_) => other.flatten_sorted(),
        }
    }
}

fn merge_sorted_owned(
    lhs_entries: Vec<(NixString, Value)>,
    lhs_pos: Option<SortedPos>,
    rhs_entries: Vec<(NixString, Value)>,
    rhs_pos: Option<SortedPos>,
) -> NixAttrs {
    let cap = lhs_entries.len() + rhs_entries.len();
    let track_pos = lhs_pos.is_some() || rhs_pos.is_some();
    let mut out_entries = Vec::with_capacity(cap);
    let mut out_pos = if track_pos {
        Vec::with_capacity(cap)
    } else {
        Vec::new()
    };

    let mut li = lhs_entries.into_iter().enumerate().peekable();
    let mut ri = rhs_entries.into_iter().enumerate().peekable();

    loop {
        match (li.peek(), ri.peek()) {
            (Some((_, (lk, _))), Some((_, (rk, _)))) => match lk.cmp(rk) {
                Ordering::Less => {
                    let (i, pair) = li.next().unwrap();
                    if track_pos {
                        out_pos.push(lhs_pos.as_ref().and_then(|p| p.get(i)));
                    }
                    out_entries.push(pair);
                }
                Ordering::Greater => {
                    let (j, pair) = ri.next().unwrap();
                    if track_pos {
                        out_pos.push(rhs_pos.as_ref().and_then(|p| p.get(j)));
                    }
                    out_entries.push(pair);
                }
                Ordering::Equal => {
                    let _ = li.next();
                    let (j, pair) = ri.next().unwrap();
                    if track_pos {
                        out_pos.push(rhs_pos.as_ref().and_then(|p| p.get(j)));
                    }
                    out_entries.push(pair);
                }
            },
            (Some(_), None) => {
                for (i, pair) in li {
                    if track_pos {
                        out_pos.push(lhs_pos.as_ref().and_then(|p| p.get(i)));
                    }
                    out_entries.push(pair);
                }
                break;
            }
            (None, Some(_)) => {
                for (j, pair) in ri {
                    if track_pos {
                        out_pos.push(rhs_pos.as_ref().and_then(|p| p.get(j)));
                    }
                    out_entries.push(pair);
                }
                break;
            }
            (None, None) => break,
        }
    }

    let pos = if track_pos {
        SortedPos::from_opts(out_pos)
    } else {
        None
    };
    NixAttrs::from_sorted_parts(out_entries, pos)
}

fn merge_sorted_refs(
    lhs_entries: &[(NixString, Value)],
    lhs_pos: Option<&SortedPos>,
    rhs_entries: &[(NixString, Value)],
    rhs_pos: Option<&SortedPos>,
) -> NixAttrs {
    let cap = lhs_entries.len() + rhs_entries.len();
    let track_pos = lhs_pos.is_some() || rhs_pos.is_some();
    let mut out_entries = Vec::with_capacity(cap);
    let mut out_pos = if track_pos {
        Vec::with_capacity(cap)
    } else {
        Vec::new()
    };

    let mut i = 0usize;
    let mut j = 0usize;
    while i < lhs_entries.len() && j < rhs_entries.len() {
        match lhs_entries[i].0.cmp(&rhs_entries[j].0) {
            Ordering::Less => {
                if track_pos {
                    out_pos.push(lhs_pos.and_then(|p| p.get(i)));
                }
                out_entries.push((lhs_entries[i].0.clone(), lhs_entries[i].1.clone()));
                i += 1;
            }
            Ordering::Greater => {
                if track_pos {
                    out_pos.push(rhs_pos.and_then(|p| p.get(j)));
                }
                out_entries.push((rhs_entries[j].0.clone(), rhs_entries[j].1.clone()));
                j += 1;
            }
            Ordering::Equal => {
                if track_pos {
                    out_pos.push(rhs_pos.and_then(|p| p.get(j)));
                }
                out_entries.push((rhs_entries[j].0.clone(), rhs_entries[j].1.clone()));
                i += 1;
                j += 1;
            }
        }
    }
    while i < lhs_entries.len() {
        if track_pos {
            out_pos.push(lhs_pos.and_then(|p| p.get(i)));
        }
        out_entries.push((lhs_entries[i].0.clone(), lhs_entries[i].1.clone()));
        i += 1;
    }
    while j < rhs_entries.len() {
        if track_pos {
            out_pos.push(rhs_pos.and_then(|p| p.get(j)));
        }
        out_entries.push((rhs_entries[j].0.clone(), rhs_entries[j].1.clone()));
        j += 1;
    }

    let pos = if track_pos {
        SortedPos::from_opts(out_pos)
    } else {
        None
    };
    NixAttrs::from_sorted_parts(out_entries, pos)
}

#[repr(transparent)]
#[derive(Clone, Debug)]
pub struct NixAttrs(pub(super) Rc<AttrsRep>);

impl Default for NixAttrs {
    fn default() -> Self {
        Self::empty()
    }
}

impl From<AttrsRep> for NixAttrs {
    fn from(rep: AttrsRep) -> Self {
        match rep {
            AttrsRep::Empty => Self::empty(),
            other => NixAttrs(Rc::new(other)),
        }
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
        let map: FxHashMap<NixString, Value> = iter
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        NixAttrs::from(map)
    }
}

impl From<BTreeMap<NixString, Value>> for NixAttrs {
    fn from(map: BTreeMap<NixString, Value>) -> Self {
        if map.is_empty() {
            return NixAttrs::empty();
        }
        let entries: Vec<(NixString, Value)> = map.into_iter().collect();
        NixAttrs::from_sorted_parts(entries, None)
    }
}

impl From<FxHashMap<NixString, Value>> for NixAttrs {
    fn from(map: FxHashMap<NixString, Value>) -> Self {
        if map.is_empty() {
            return NixAttrs::empty();
        }
        let mut entries: Vec<(NixString, Value)> = map.into_iter().collect();
        entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        NixAttrs::from_sorted_parts(entries, None)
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
    #[inline]
    pub fn empty() -> Self {
        NixAttrs(EMPTY_ATTRS.with(Rc::clone))
    }

    #[inline]
    pub(crate) fn from_sorted_parts(
        entries: Vec<(NixString, Value)>,
        pos: Option<SortedPos>,
    ) -> Self {
        if entries.is_empty() {
            return NixAttrs::empty();
        }
        let len = entries.len();
        let boxed = entries.into_boxed_slice();
        if len <= SORTED_ATTRS_MAX {
            NixAttrs(Rc::new(AttrsRep::Sorted { entries: boxed, pos }))
        } else {
            NixAttrs(Rc::new(AttrsRep::Indexed(Box::new(IndexedAttrs {
                entries: boxed,
                pos,
                index: OnceCell::new(),
            }))))
        }
    }

    /// Construct a new attrset by transforming each value while preserving sorted key order.
    pub(crate) fn map_values<F>(&self, mut f: F) -> Self
    where
        F: FnMut(&NixString, &Value) -> Value,
    {
        match self.0.as_ref() {
            AttrsRep::Empty => NixAttrs::empty(),
            AttrsRep::Sorted { entries, .. } => {
                let mut out = Vec::with_capacity(entries.len());
                for (k, v) in entries.iter() {
                    out.push((k.clone(), f(k, v)));
                }
                Self::from_sorted_parts(out, None)
            }
            AttrsRep::Indexed(m) => {
                let mut out = Vec::with_capacity(m.entries.len());
                for (k, v) in m.entries.iter() {
                    out.push((k.clone(), f(k, v)));
                }
                Self::from_sorted_parts(out, None)
            }
            AttrsRep::KV { name, value } => {
                let out = vec![
                    (NAME.clone(), f(&NAME, name)),
                    (VALUE.clone(), f(&VALUE, value)),
                ];
                Self::from_sorted_parts(out, None)
            }
            AttrsRep::Overlay(_) => {
                let mut out = Vec::with_capacity(self.len());
                for (k, v) in self.iter_sorted() {
                    out.push((k.clone(), f(k, v)));
                }
                Self::from_sorted_parts(out, None)
            }
        }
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
        let lhs_len = self.0.len();
        let rhs_len = other.0.len();
        match (self.0.as_ref(), other.0.as_ref()) {
            (AttrsRep::Empty, AttrsRep::Empty) => return self,
            (AttrsRep::Empty, _) => return other,
            (_, AttrsRep::Empty) => return self,
            (AttrsRep::KV { .. }, AttrsRep::KV { .. }) => return other,
            _ => {}
        }

        // Fast zero-copy O(|other|) bounded persistent overlay when updating a large shared `self`.
        if Rc::strong_count(&self.0) > 1
            && lhs_len >= OVERLAY_MIN_BASE_LEN
            && rhs_len.saturating_mul(4) <= lhs_len
            && self.0.overlay_depth() < OVERLAY_MAX_DEPTH
        {
            let mut added = 0usize;
            for k in other.keys() {
                if !self.0.contains(k.as_bstr()) {
                    added += 1;
                }
            }
            let depth = self.0.overlay_depth() + 1;
            return AttrsRep::Overlay(Box::new(OverlayAttrs {
                base: self.0,
                delta: other.0,
                len: lhs_len + added,
                depth,
            }))
            .into();
        }

        // Fast zero-copy path when neither side is an overlay and both have sorted flat slices.
        if !matches!(self.0.as_ref(), AttrsRep::Overlay(_))
            && !matches!(other.0.as_ref(), AttrsRep::Overlay(_))
            && !matches!(self.0.as_ref(), AttrsRep::KV { .. })
            && !matches!(other.0.as_ref(), AttrsRep::KV { .. })
            && (Rc::strong_count(&self.0) > 1 || Rc::strong_count(&other.0) > 1)
        {
            let (l_entries, l_pos) = match self.0.as_ref() {
                AttrsRep::Sorted { entries, pos } => (entries.as_ref(), pos.as_ref()),
                AttrsRep::Indexed(m) => (m.entries.as_ref(), m.pos.as_ref()),
                _ => unreachable!(),
            };
            let (r_entries, r_pos) = match other.0.as_ref() {
                AttrsRep::Sorted { entries, pos } => (entries.as_ref(), pos.as_ref()),
                AttrsRep::Indexed(m) => (m.entries.as_ref(), m.pos.as_ref()),
                _ => unreachable!(),
            };
            return merge_sorted_refs(l_entries, l_pos, r_entries, r_pos);
        }

        let (lhs_entries, lhs_pos) = match Rc::try_unwrap(self.0) {
            Ok(rep) => rep.into_sorted_parts(),
            Err(shared) => shared.flatten_sorted(),
        };
        let (rhs_entries, rhs_pos) = match Rc::try_unwrap(other.0) {
            Ok(rep) => rep.into_sorted_parts(),
            Err(shared) => shared.flatten_sorted(),
        };
        merge_sorted_owned(lhs_entries, lhs_pos, rhs_entries, rhs_pos)
    }

    /// Return the number of key-value entries in an attrset.
    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.len() == 0
    }

    /// Select a value from an attribute set by key.
    #[inline]
    pub fn select<K>(&self, key: &K) -> Option<&Value>
    where
        K: Borrow<BStr> + ?Sized,
    {
        self.0.select(key.borrow())
    }

    #[inline]
    pub(crate) fn select_cached(
        &self,
        key: &NixString,
        key_hash: u64,
        hint: &std::cell::Cell<u32>,
    ) -> Option<&Value> {
        self.0.select_cached(key, key_hash, hint)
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
            AttrsRep::Empty => KeyValue::Empty,
            AttrsRep::KV { name, value } => KeyValue::KV {
                name,
                value,
                at: IterKV::default(),
            },
            AttrsRep::Sorted { entries, .. } => KeyValue::Slice(entries.iter()),
            AttrsRep::Indexed(m) => KeyValue::Slice(m.entries.iter()),
            AttrsRep::Overlay(_) => {
                let mut out = Vec::with_capacity(self.len());
                let mut seen =
                    FxHashSet::with_capacity_and_hasher(self.len(), rustc_hash::FxBuildHasher);
                self.0.collect_refs(&mut out, &mut seen);
                KeyValue::OwnedVec(out.into_iter())
            }
        })
    }

    /// Same as iter(), but marks call sites which rely on the
    /// iteration being lexicographic.
    pub fn iter_sorted(&self) -> Iter<KeyValue<'_>> {
        Iter(match self.0.as_ref() {
            AttrsRep::Empty => KeyValue::Empty,
            AttrsRep::KV { name, value } => KeyValue::KV {
                name,
                value,
                at: IterKV::default(),
            },
            AttrsRep::Sorted { entries, .. } => KeyValue::Slice(entries.iter()),
            AttrsRep::Indexed(m) => KeyValue::Slice(m.entries.iter()),
            AttrsRep::Overlay(_) => {
                let mut out = Vec::with_capacity(self.len());
                let mut seen =
                    FxHashSet::with_capacity_and_hasher(self.len(), rustc_hash::FxBuildHasher);
                self.0.collect_refs(&mut out, &mut seen);
                out.sort_unstable_by_key(|(k, _)| *k);
                KeyValue::OwnedVec(out.into_iter())
            }
        })
    }

    /// Same as [IntoIterator::into_iter], but marks call sites which rely on the
    /// iteration being lexicographic.
    pub fn into_iter_sorted(self) -> OwnedAttrsIterator {
        let entries = match Rc::try_unwrap(self.0) {
            Ok(rep) => rep.into_sorted_parts().0,
            Err(rc) => rc.flatten_sorted().0,
        };
        if entries.is_empty() {
            OwnedAttrsIterator(IntoIterRepr::Empty)
        } else {
            OwnedAttrsIterator(IntoIterRepr::Finite(entries.into_iter()))
        }
    }

    /// Construct an iterator over all the keys of the attribute set
    pub fn keys(&self) -> Keys<'_> {
        Keys(match self.0.as_ref() {
            AttrsRep::Empty => KeysInner::Empty,
            AttrsRep::KV { .. } => KeysInner::KV(IterKV::default()),
            AttrsRep::Sorted { entries, .. } => KeysInner::Slice(entries.iter()),
            AttrsRep::Indexed(m) => KeysInner::Slice(m.entries.iter()),
            AttrsRep::Overlay(_) => {
                let mut out = Vec::with_capacity(self.len());
                let mut seen =
                    FxHashSet::with_capacity_and_hasher(self.len(), rustc_hash::FxBuildHasher);
                self.0.collect_refs(&mut out, &mut seen);
                let ks: Vec<&NixString> = out.into_iter().map(|(k, _)| k).collect();
                KeysInner::OwnedVec(ks.into_iter())
            }
        })
    }

    /// Same as [Self::keys], but marks call sites which rely on the
    /// iteration being lexicographic.
    pub fn keys_sorted(&self) -> Keys<'_> {
        Keys(match self.0.as_ref() {
            AttrsRep::Empty => KeysInner::Empty,
            AttrsRep::KV { .. } => KeysInner::KV(IterKV::default()),
            AttrsRep::Sorted { entries, .. } => KeysInner::Slice(entries.iter()),
            AttrsRep::Indexed(m) => KeysInner::Slice(m.entries.iter()),
            AttrsRep::Overlay(_) => {
                let mut out = Vec::with_capacity(self.len());
                let mut seen =
                    FxHashSet::with_capacity_and_hasher(self.len(), rustc_hash::FxBuildHasher);
                self.0.collect_refs(&mut out, &mut seen);
                let mut ks: Vec<&NixString> = out.into_iter().map(|(k, _)| k).collect();
                ks.sort_unstable();
                KeysInner::OwnedVec(ks.into_iter())
            }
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
        Self::construct_from_drain(count, stack_slice.drain(..), spans)
    }

    /// Construct an attribute set directly from a drained `(key, value)` sequence (most recent
    /// pairs at the end of the iterator) without reallocating `stack_slice`.
    pub(crate) fn construct_from_drain<I>(
        count: usize,
        mut iter: I,
        spans: &[Span],
    ) -> Result<Result<Self, CatchableErrorKind>, ErrorKind>
    where
        I: DoubleEndedIterator<Item = Value> + ExactSizeIterator,
    {
        debug_assert!(
            iter.len() == count * 2,
            "construct_attrs called with count == {}, but iter.len() == {}",
            count,
            iter.len(),
        );
        debug_assert!(
            spans.len() == count || spans.is_empty(),
            "construct_attrs called with count == {}, but spans.len() == {}",
            count,
            spans.len(),
        );

        // Optimisation: Empty attribute set
        if count == 0 {
            return Ok(Ok(NixAttrs::empty()));
        }

        // Optimisation: KV pattern
        if count == 2 {
            let v1 = iter.next().unwrap();
            let v2 = iter.next().unwrap();
            let v3 = iter.next().unwrap();
            let v4 = iter.next().unwrap();
            let mut arr = [v1, v2, v3, v4];
            if let Some(kv) = attempt_optimise_kv(&mut arr) {
                return Ok(Ok(kv));
            }
            return Self::construct_from_slice_rev(arr.into_iter().rev(), count, spans);
        }

        Self::construct_from_slice_rev(iter.rev(), count, spans)
    }

    fn construct_from_slice_rev<I>(
        mut rev_vals: I,
        count: usize,
        spans: &[Span],
    ) -> Result<Result<Self, CatchableErrorKind>, ErrorKind>
    where
        I: Iterator<Item = Value>,
    {
        if !spans.is_empty() {
            let mut items: Vec<(NixString, Value, Span)> = Vec::with_capacity(count);
            let mut spans_rev = spans.iter().rev().copied();

            for _ in 0..count {
                let value = rev_vals.next().unwrap();
                let key = rev_vals.next().unwrap();
                let span = spans_rev.next().unwrap();

                match key {
                    Value::String(ks) => items.push((ks, value, span)),
                    Value::Null => continue,
                    Value::Catchable(err) => return Ok(Err(*err)),
                    other => return Err(ErrorKind::InvalidAttributeName(other)),
                }
            }

            if items.is_empty() {
                return Ok(Ok(NixAttrs::empty()));
            }
            items.sort_unstable_by(|(a, _, _), (b, _, _)| a.cmp(b));
            for w in items.windows(2) {
                if w[0].0 == w[1].0 {
                    return Err(ErrorKind::DuplicateAttrsKey {
                        key: w[0].0.to_string(),
                    });
                }
            }
            let mut entries = Vec::with_capacity(items.len());
            let mut pos = Vec::with_capacity(items.len());
            for (k, v, sp) in items {
                entries.push((k, v));
                pos.push(sp);
            }
            return Ok(Ok(Self::from_sorted_parts(
                entries,
                Some(SortedPos::All(pos.into_boxed_slice())),
            )));
        }

        let mut entries: Vec<(NixString, Value)> = Vec::with_capacity(count);
        for _ in 0..count {
            let value = rev_vals.next().unwrap();
            let key = rev_vals.next().unwrap();

            match key {
                Value::String(ks) => entries.push((ks, value)),
                Value::Null => continue,
                Value::Catchable(err) => return Ok(Err(*err)),
                other => return Err(ErrorKind::InvalidAttributeName(other)),
            }
        }

        if entries.is_empty() {
            return Ok(Ok(NixAttrs::empty()));
        }
        entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        for w in entries.windows(2) {
            if w[0].0 == w[1].0 {
                return Err(ErrorKind::DuplicateAttrsKey {
                    key: w[0].0.to_string(),
                });
            }
        }
        Ok(Ok(Self::from_sorted_parts(entries, None)))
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
            return NixAttrs::empty();
        }
        if matches!(
            (self.0.as_ref(), other.0.as_ref()),
            (AttrsRep::KV { .. }, AttrsRep::KV { .. })
        ) {
            return other.clone();
        }

        let l_len = self.len();
        let r_len = other.len();
        if l_len.saturating_mul(8) < r_len {
            let mut items: Vec<(NixString, Value, Option<Span>)> = Vec::with_capacity(l_len);
            let mut any_pos = false;
            for k in self.keys() {
                if let Some(val) = other.select(k) {
                    let sp = other.get_attr_pos(k);
                    if sp.is_some() {
                        any_pos = true;
                    }
                    items.push((k.clone(), val.clone(), sp));
                }
            }
            if items.is_empty() {
                return NixAttrs::empty();
            }
            items.sort_unstable_by(|(a, _, _), (b, _, _)| a.cmp(b));
            if any_pos {
                let mut entries = Vec::with_capacity(items.len());
                let mut pos = Vec::with_capacity(items.len());
                for (k, v, sp) in items {
                    entries.push((k, v));
                    pos.push(sp);
                }
                return Self::from_sorted_parts(entries, SortedPos::from_opts(pos));
            }
            return Self::from_sorted_parts(
                items.into_iter().map(|(k, v, _)| (k, v)).collect(),
                None,
            );
        }

        if r_len.saturating_mul(8) < l_len {
            let mut items: Vec<(NixString, Value, Option<Span>)> = Vec::with_capacity(r_len);
            let mut any_pos = false;
            for (k, val) in other.iter() {
                if self.0.contains(k.as_bstr()) {
                    let sp = other.get_attr_pos(k);
                    if sp.is_some() {
                        any_pos = true;
                    }
                    items.push((k.clone(), val.clone(), sp));
                }
            }
            if items.is_empty() {
                return NixAttrs::empty();
            }
            items.sort_unstable_by(|(a, _, _), (b, _, _)| a.cmp(b));
            if any_pos {
                let mut entries = Vec::with_capacity(items.len());
                let mut pos = Vec::with_capacity(items.len());
                for (k, v, sp) in items {
                    entries.push((k, v));
                    pos.push(sp);
                }
                return Self::from_sorted_parts(entries, SortedPos::from_opts(pos));
            }
            return Self::from_sorted_parts(
                items.into_iter().map(|(k, v, _)| (k, v)).collect(),
                None,
            );
        }

        // General sorted two-pointer intersection.
        let (l_pairs, _) = self.0.flatten_sorted();
        let (r_pairs, r_pos) = other.0.flatten_sorted();
        let mut out_entries = Vec::with_capacity(std::cmp::min(l_pairs.len(), r_pairs.len()));
        let mut out_pos = if r_pos.is_some() {
            Vec::with_capacity(std::cmp::min(l_pairs.len(), r_pairs.len()))
        } else {
            Vec::new()
        };
        let mut i = 0usize;
        let mut j = 0usize;
        while i < l_pairs.len() && j < r_pairs.len() {
            match l_pairs[i].0.cmp(&r_pairs[j].0) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    if let Some(ref p) = r_pos {
                        out_pos.push(p.get(j));
                    }
                    out_entries.push((r_pairs[j].0.clone(), r_pairs[j].1.clone()));
                    i += 1;
                    j += 1;
                }
            }
        }
        let pos = r_pos.and_then(|_| SortedPos::from_opts(out_pos));
        Self::from_sorted_parts(out_entries, pos)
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
                        Self::from_sorted_parts(vec![(NAME.clone(), name.clone())], None)
                    }
                    (false, true) => {
                        Self::from_sorted_parts(vec![(VALUE.clone(), value.clone())], None)
                    }
                }
            }
            AttrsRep::Sorted { entries, pos } => filter_sorted_entries(entries, pos.as_ref(), keys),
            AttrsRep::Indexed(m) => filter_sorted_entries(&m.entries, m.pos.as_ref(), keys),
            AttrsRep::Overlay(_) => {
                let (entries, pos) = self.0.flatten_sorted();
                filter_sorted_entries(&entries, pos.as_ref(), keys)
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

fn filter_sorted_entries(
    entries: &[(NixString, Value)],
    pos: Option<&SortedPos>,
    keys: &FxHashSet<NixString>,
) -> NixAttrs {
    let mut out_entries = Vec::with_capacity(entries.len());
    let mut kept_indices = if pos.is_some() {
        Vec::with_capacity(entries.len())
    } else {
        Vec::new()
    };
    for (i, (k, v)) in entries.iter().enumerate() {
        if !keys.contains(k) {
            out_entries.push((k.clone(), v.clone()));
            if pos.is_some() {
                kept_indices.push(i);
            }
        }
    }
    if out_entries.is_empty() {
        return NixAttrs::empty();
    }
    let out_pos = pos.and_then(|p| p.filter_by_indices(&kept_indices));
    NixAttrs::from_sorted_parts(out_entries, out_pos)
}

impl IntoIterator for NixAttrs {
    type Item = (NixString, Value);
    type IntoIter = OwnedAttrsIterator;

    fn into_iter(self) -> Self::IntoIter {
        let entries = match Rc::try_unwrap(self.0) {
            Ok(rep) => rep.into_sorted_parts().0,
            Err(rc) => rc.flatten_sorted().0,
        };
        if entries.is_empty() {
            OwnedAttrsIterator(IntoIterRepr::Empty)
        } else {
            OwnedAttrsIterator(IntoIterRepr::Finite(entries.into_iter()))
        }
    }
}

/// In Nix, name/value attribute pairs are frequently constructed from
/// literals. This particular case should avoid allocation of a map,
/// additional heap values etc. and use the optimised `KV` variant
/// instead.
fn attempt_optimise_kv(slice: &mut [Value]) -> Option<NixAttrs> {
    let (name_idx, value_idx) = {
        match (&slice[2], &slice[0]) {
            (Value::String(s1), Value::String(s2)) if (*s1 == *NAME && *s2 == *VALUE) => (3, 1),
            (Value::String(s1), Value::String(s2)) if (*s1 == *VALUE && *s2 == *NAME) => (1, 3),
            _ => return None,
        }
    };

    Some(NixAttrs::from_kv(
        slice[name_idx].clone(),
        slice[value_idx].clone(),
    ))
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

    Slice(std::slice::Iter<'a, (NixString, Value)>),

    OwnedVec(std::vec::IntoIter<(&'a NixString, &'a Value)>),
}

/// Iterator over a Nix attribute set.
#[repr(transparent)]
pub struct Iter<T>(T);

impl<'a> Iterator for Iter<KeyValue<'a>> {
    type Item = (&'a NixString, &'a Value);

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            KeyValue::Slice(inner) => inner.next().map(|(k, v)| (k, v)),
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
            KeyValue::OwnedVec(inner) => inner.next(),
        }
    }
}

impl ExactSizeIterator for Iter<KeyValue<'_>> {
    fn len(&self) -> usize {
        match &self.0 {
            KeyValue::Empty => 0,
            KeyValue::KV { .. } => 2,
            KeyValue::Slice(inner) => inner.len(),
            KeyValue::OwnedVec(inner) => inner.len(),
        }
    }
}

enum KeysInner<'a> {
    Empty,
    KV(IterKV),
    Slice(std::slice::Iter<'a, (NixString, Value)>),
    OwnedVec(std::vec::IntoIter<&'a NixString>),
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
            KeysInner::Slice(s) => s.next().map(|(k, _)| k),
            KeysInner::OwnedVec(v) => v.next(),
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
            KeysInner::Slice(s) => s.len(),
            KeysInner::OwnedVec(v) => v.len(),
        }
    }
}

/// Internal representation of an owning attrset iterator
pub enum IntoIterRepr {
    Empty,
    Finite(std::vec::IntoIter<(NixString, Value)>),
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
        }
    }
}

impl ExactSizeIterator for OwnedAttrsIterator {
    fn len(&self) -> usize {
        match &self.0 {
            IntoIterRepr::Empty => 0,
            IntoIterRepr::Finite(inner) => inner.len(),
        }
    }
}

impl DoubleEndedIterator for OwnedAttrsIterator {
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IntoIterRepr::Empty => None,
            IntoIterRepr::Finite(inner) => inner.next_back(),
        }
    }
}
