//! This module implements Nix language strings.
//!
//! See [`NixString`] for more information about the internals of string values

use bstr::{BStr, BString, ByteSlice, Chars};
use rnix::ast;
use rustc_hash::FxHasher;
use std::alloc::dealloc;
use std::alloc::{Layout, alloc, handle_alloc_error};
use std::borrow::{Borrow, Cow};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fmt::{self, Debug, Display};
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::Deserialize;
use serde::de::{Deserializer, Visitor};

mod context;

pub use context::{NixContext, NixContextElement};

const IMMORTAL_REFCOUNT: u32 = u32::MAX;

/// This type is never instantiated, but serves to document the memory layout of the actual heap
/// allocation for Nix strings (16-byte header, now atomically refcounted).
#[allow(dead_code)]
#[repr(C)]
struct NixStringInner {
    /// The string context, if any.
    context: Option<Arc<NixContext>>,
    /// Atomic reference count (`IMMORTAL_REFCOUNT` for interned strings).
    refcount: AtomicU32,
    /// The length of the data, stored *inline in the allocation*.
    length: u32,
    /// The actual data for the string itself. Will always be `length` bytes long.
    data: [u8],
}

#[allow(clippy::zst_offset)]
impl NixStringInner {
    const RC_OFFSET: usize = std::mem::size_of::<Option<Arc<NixContext>>>();
    const LEN_OFFSET: usize = Self::RC_OFFSET + std::mem::size_of::<AtomicU32>();
    const DATA_OFFSET: usize = Self::LEN_OFFSET + std::mem::size_of::<u32>();

    fn layout(len: usize) -> Layout {
        let header = Layout::from_size_align(
            Self::DATA_OFFSET,
            std::mem::align_of::<Option<Arc<NixContext>>>(),
        )
        .unwrap();
        let (layout, data_offset) = header.extend(Layout::array::<u8>(len).unwrap()).unwrap();
        debug_assert_eq!(data_offset, Self::DATA_OFFSET);
        layout
    }

    unsafe fn layout_of(this: NonNull<c_void>) -> Layout {
        unsafe { Self::layout(Self::len(this)) }
    }

    fn alloc(len: usize, initial_rc: u32) -> NonNull<c_void> {
        let len_u32 = u32::try_from(len).expect("NixString length exceeds u32::MAX");
        let layout = Self::layout(len);
        debug_assert_ne!(layout.size(), 0);
        unsafe {
            let ptr = alloc(layout);
            if let Some(this) = NonNull::new(ptr as *mut c_void) {
                let base = this.as_ptr() as *mut u8;
                (base.add(Self::RC_OFFSET) as *mut AtomicU32).write(AtomicU32::new(initial_rc));
                (base.add(Self::LEN_OFFSET) as *mut u32).write(len_u32);
                debug_assert_eq!(Self::len(this), len);
                this
            } else {
                handle_alloc_error(layout);
            }
        }
    }

    unsafe fn dealloc(this: NonNull<c_void>) {
        unsafe {
            ptr::drop_in_place(Self::context_ptr(this));
            let layout = Self::layout_of(this);
            dealloc(this.as_ptr() as *mut u8, layout)
        }
    }

    #[inline]
    unsafe fn refcount_ref<'a>(this: NonNull<c_void>) -> &'a AtomicU32 {
        unsafe { &*((this.as_ptr() as *const u8).add(Self::RC_OFFSET) as *const AtomicU32) }
    }

    #[inline]
    unsafe fn len(this: NonNull<c_void>) -> usize {
        unsafe { *((this.as_ptr() as *const u8).add(Self::LEN_OFFSET) as *const u32) as usize }
    }

    #[inline]
    unsafe fn context_ptr(this: NonNull<c_void>) -> *mut Option<Arc<NixContext>> {
        this.as_ptr() as *mut Option<Arc<NixContext>>
    }

    #[inline]
    unsafe fn context_ref<'a>(this: NonNull<c_void>) -> &'a Option<Arc<NixContext>> {
        unsafe { Self::context_ptr(this).as_ref().unwrap() }
    }

    #[inline]
    unsafe fn data_ptr(this: NonNull<c_void>) -> *mut u8 {
        unsafe { (this.as_ptr() as *mut u8).add(Self::DATA_OFFSET) }
    }

    #[inline]
    unsafe fn data_slice<'a>(this: NonNull<c_void>) -> &'a [u8] {
        unsafe {
            let len = Self::len(this);
            let data = Self::data_ptr(this);
            slice::from_raw_parts(data, len)
        }
    }

    #[allow(dead_code)]
    unsafe fn data_slice_mut<'a>(this: NonNull<c_void>) -> &'a mut [u8] {
        unsafe {
            let len = Self::len(this);
            let data = Self::data_ptr(this);
            slice::from_raw_parts_mut(data, len)
        }
    }
}

#[derive(Default)]
struct InternerInner {
    map: hashbrown::HashTable<NonNull<c_void>>,
}

unsafe impl Send for InternerInner {}

fn hash<T>(s: T) -> u64
where
    T: Hash,
{
    let mut hasher = FxHasher::default();
    s.hash(&mut hasher);
    hasher.finish()
}

impl InternerInner {
    pub fn intern(&mut self, contents: &[u8]) -> NixString {
        if contents.len() > MAX_INTERN_LEN {
            return NixString::new_inner(contents, None, 1);
        }
        let hashed = hash(contents);
        if let Some(s) = self
            .map
            .find(hashed, |m| unsafe { NixStringInner::data_slice(*m) == contents })
        {
            return NixString(*s);
        }
        if self.map.len() >= MAX_INTERNED_STRINGS {
            return NixString::new_inner(contents, None, 1);
        }

        let string = NixString::new_inner(contents, None, IMMORTAL_REFCOUNT);
        self.map.insert_unique(hashed, string.0, |val| unsafe {
            hash(NixStringInner::data_slice(*val))
        });
        string
    }
}

#[derive(Default)]
struct Interner(RefCell<InternerInner>);

impl Interner {
    pub fn intern(&self, s: &[u8]) -> NixString {
        self.0.borrow_mut().intern(s)
    }
}

thread_local! {
    static INTERNER: Interner = Interner::default();
}

/// Nix string values
///
/// # Internals
///
/// For performance reasons (to keep allocations small, and to avoid indirections), [`NixString`] is
/// represented as a single *thin* pointer to a packed data structure containing the
/// the string data (which is a raw byte array, to match the Nix
/// string semantics that allow any array of bytes to be represented by a string) and optionally a [context][NixContext].
///
/// This memory representation is documented in [`NixStringInner`], but since Rust prefers to deal
/// with slices via *fat pointers* (pointers that include the length in the *pointer*, not in the
/// heap allocation), we have to do mostly manual layout management and allocation for this
/// representation. See the documentation for the methods of [`NixStringInner`] for more information
pub struct NixString(NonNull<c_void>);

unsafe impl Send for NixString {}
unsafe impl Sync for NixString {}

impl Drop for NixString {
    fn drop(&mut self) {
        unsafe {
            let rc = NixStringInner::refcount_ref(self.0);
            if rc.load(Ordering::Relaxed) == IMMORTAL_REFCOUNT {
                return;
            }
            if rc.fetch_sub(1, Ordering::Release) == 1 {
                std::sync::atomic::fence(Ordering::Acquire);
                NixStringInner::dealloc(self.0);
            }
        }
    }
}

impl Clone for NixString {
    #[inline]
    fn clone(&self) -> Self {
        unsafe {
            let rc = NixStringInner::refcount_ref(self.0);
            let prev = rc.load(Ordering::Relaxed);
            if prev != IMMORTAL_REFCOUNT {
                let old = rc.fetch_add(1, Ordering::Relaxed);
                if old == IMMORTAL_REFCOUNT - 1 {
                    rc.store(IMMORTAL_REFCOUNT, Ordering::Relaxed);
                }
            }
            Self(self.0)
        }
    }
}

impl Debug for NixString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(ctx) = self.context() {
            f.debug_struct("NixString")
                .field("context", ctx)
                .field("data", &self.as_bstr())
                .finish()
        } else {
            write!(f, "{:?}", self.as_bstr())
        }
    }
}

impl PartialEq for NixString {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 || self.as_bstr() == other.as_bstr()
    }
}

impl Eq for NixString {}

impl PartialEq<&[u8]> for NixString {
    fn eq(&self, other: &&[u8]) -> bool {
        **self == **other
    }
}

impl PartialEq<&str> for NixString {
    fn eq(&self, other: &&str) -> bool {
        **self == other.as_bytes()
    }
}

impl PartialOrd for NixString {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NixString {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        if self.0 == other.0 {
            return std::cmp::Ordering::Equal;
        }
        self.as_bstr().cmp(other.as_bstr())
    }
}

impl From<Box<BStr>> for NixString {
    fn from(value: Box<BStr>) -> Self {
        Self::new(&value, None)
    }
}

impl From<BString> for NixString {
    fn from(value: BString) -> Self {
        Self::new(&value, None)
    }
}

impl From<&BStr> for NixString {
    fn from(value: &BStr) -> Self {
        value.to_owned().into()
    }
}

impl From<&[u8]> for NixString {
    fn from(value: &[u8]) -> Self {
        Self::from(value.to_owned())
    }
}

impl From<Vec<u8>> for NixString {
    fn from(value: Vec<u8>) -> Self {
        value.into_boxed_slice().into()
    }
}

impl From<Box<[u8]>> for NixString {
    fn from(value: Box<[u8]>) -> Self {
        Self::new(&value, None)
    }
}

impl From<&str> for NixString {
    fn from(s: &str) -> Self {
        s.as_bytes().into()
    }
}

impl From<String> for NixString {
    fn from(s: String) -> Self {
        s.into_bytes().into()
    }
}

impl From<Box<str>> for NixString {
    fn from(s: Box<str>) -> Self {
        s.into_boxed_bytes().into()
    }
}

impl From<ast::Ident> for NixString {
    fn from(ident: ast::Ident) -> Self {
        Self::intern(ident.ident_token().unwrap().text().as_bytes())
    }
}

impl<'a> From<&'a NixString> for &'a BStr {
    fn from(s: &'a NixString) -> Self {
        s.as_bstr()
    }
}

// No impl From<NixString> for String, that one quotes.

impl From<NixString> for BString {
    fn from(s: NixString) -> Self {
        s.as_bstr().to_owned()
    }
}

impl AsRef<[u8]> for NixString {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl Borrow<BStr> for NixString {
    fn borrow(&self) -> &BStr {
        self.as_bstr()
    }
}

impl Hash for NixString {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_bstr().hash(state)
    }
}

impl<'de> Deserialize<'de> for NixString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StringVisitor;

        impl Visitor<'_> for StringVisitor {
            type Value = NixString;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a valid Nix string")
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(v.into())
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(v.into())
            }
        }

        deserializer.deserialize_string(StringVisitor)
    }
}

impl Deref for NixString {
    type Target = BStr;

    fn deref(&self) -> &Self::Target {
        self.as_bstr()
    }
}

#[cfg(feature = "arbitrary")]
mod arbitrary {
    use super::*;
    use proptest::prelude::{Arbitrary, any_with};
    use proptest::strategy::{BoxedStrategy, Strategy};

    impl Arbitrary for NixString {
        type Parameters = <String as Arbitrary>::Parameters;

        type Strategy = BoxedStrategy<Self>;

        fn arbitrary_with(args: Self::Parameters) -> Self::Strategy {
            any_with::<String>(args).prop_map(Self::from).boxed()
        }
    }
}

const MAX_INTERN_LEN: usize = 64;
const MAX_INTERNED_STRINGS: usize = 131_072;

impl NixString {
    fn new(contents: &[u8], context: Option<Arc<NixContext>>) -> Self {
        debug_assert!(
            !context.as_deref().is_some_and(NixContext::is_empty),
            "BUG: initialized with empty context"
        );

        if !cfg!(feature = "no_leak")
            && contents.len() <= MAX_INTERN_LEN
            && context.is_none()
        {
            return INTERNER.with(|i| i.intern(contents));
        }

        Self::new_inner(contents, context, 1)
    }

    /// Create an immortal contextless string (zero atomic refcount operations on clone/drop).
    pub(crate) fn new_immortal(contents: &[u8]) -> Self {
        Self::new_inner(contents, None, IMMORTAL_REFCOUNT)
    }

    /// Intern a contextless string slice into the bounded thread-local interner when short enough.
    pub(crate) fn intern(contents: &[u8]) -> Self {
        if !cfg!(feature = "no_leak") && contents.len() <= MAX_INTERN_LEN {
            return INTERNER.with(|i| i.intern(contents));
        }
        Self::new_inner(contents, None, 1)
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    fn new_inner(contents: &[u8], context: Option<Arc<NixContext>>, initial_rc: u32) -> Self {
        unsafe {
            let inner = NixStringInner::alloc(contents.len(), initial_rc);
            NixStringInner::context_ptr(inner).write(context);
            NixStringInner::data_ptr(inner)
                .copy_from_nonoverlapping(contents.as_ptr(), contents.len());
            Self(inner)
        }
    }

    pub fn new_inherit_context_from<T: AsRef<[u8]>>(other: &NixString, new_contents: T) -> Self {
        Self::new(new_contents.as_ref(), other.context_arc().cloned())
    }

    pub fn new_context_from<T: AsRef<[u8]>>(context: NixContext, contents: T) -> Self {
        Self::new(
            contents.as_ref(),
            if context.is_empty() {
                None
            } else {
                Some(Arc::new(context))
            },
        )
    }

    pub(crate) fn new_context_from_arc<T: AsRef<[u8]>>(
        context: Option<Arc<NixContext>>,
        contents: T,
    ) -> Self {
        let normalized = context.filter(|c| !c.is_empty());
        Self::new(contents.as_ref(), normalized)
    }

    /// Union `other` into `acc` in O(1) when either is empty or both share the same `Arc`.
    pub(crate) fn extend_context_arc(
        acc: &mut Option<Arc<NixContext>>,
        other: Option<Arc<NixContext>>,
    ) {
        let Some(other_arc) = other else {
            return;
        };
        if other_arc.is_empty() {
            return;
        }
        match acc {
            None => *acc = Some(other_arc),
            Some(acc_arc) => {
                if Arc::ptr_eq(acc_arc, &other_arc) {
                    return;
                }
                let dst = Arc::make_mut(acc_arc);
                match Arc::try_unwrap(other_arc) {
                    Ok(owned) => dst.extend(owned),
                    Err(shared) => dst.extend(shared.iter().cloned()),
                }
            }
        }
    }

    pub fn as_bstr(&self) -> &BStr {
        BStr::new(self.as_bytes())
    }

    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: There's no way to construct an uninitialized NixString (see the SAFETY comment in
        // `new`)
        unsafe { NixStringInner::data_slice(self.0) }
    }

    /// Returns a &str if the NixString is a valid UTF-8 string.
    pub fn as_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(self.as_bytes())
    }

    /// Return a displayable representation of the string as an
    /// identifier.
    ///
    /// This is used when printing out strings used as e.g. attribute
    /// set keys, as those are only escaped in the presence of special
    /// characters.
    pub fn ident_str(&self) -> Cow<'_, str> {
        let escaped = match self.to_str_lossy() {
            Cow::Borrowed(s) => nix_escape_string(s),
            Cow::Owned(s) => nix_escape_string(&s).into_owned().into(),
        };
        match escaped {
            // A borrowed string is unchanged and can be returned as
            // is.
            Cow::Borrowed(_) => {
                if is_valid_nix_identifier(&escaped) && !is_keyword(&escaped) {
                    escaped
                } else {
                    Cow::Owned(format!("\"{escaped}\""))
                }
            }

            // An owned string has escapes, and needs the outer quotes
            // for display.
            Cow::Owned(s) => Cow::Owned(format!("\"{s}\"")),
        }
    }

    pub fn concat(&self, other: &Self) -> Self {
        let a = self.as_bytes();
        let b = other.as_bytes();
        let total = a.len().checked_add(b.len()).expect("NixString concat overflow");
        let mut context = self.context_arc().cloned();
        Self::extend_context_arc(&mut context, other.context_arc().cloned());

        if !cfg!(feature = "no_leak") && total <= MAX_INTERN_LEN && context.is_none() {
            let mut buf = [0u8; MAX_INTERN_LEN];
            buf[..a.len()].copy_from_slice(a);
            buf[a.len()..total].copy_from_slice(b);
            return INTERNER.with(|i| i.intern(&buf[..total]));
        }

        unsafe {
            let inner = NixStringInner::alloc(total, 1);
            NixStringInner::context_ptr(inner).write(context);
            let dst = NixStringInner::data_ptr(inner);
            dst.copy_from_nonoverlapping(a.as_ptr(), a.len());
            dst.add(a.len()).copy_from_nonoverlapping(b.as_ptr(), b.len());
            Self(inner)
        }
    }

    pub(crate) fn context_arc(&self) -> Option<&Arc<NixContext>> {
        let context = unsafe { NixStringInner::context_ref(self.0).as_ref() };
        debug_assert!(
            !context.is_some_and(|c| c.is_empty()),
            "BUG: empty context"
        );
        context
    }

    pub(crate) fn context(&self) -> Option<&NixContext> {
        // SAFETY: There's no way to construct an uninitialized or invalid NixString (see the SAFETY
        // comment in `new`).
        //
        // Also, we're using the same lifetime and mutability as self, to fit the
        // pointer-to-reference conversion rules
        let context = unsafe { NixStringInner::context_ref(self.0).as_deref() };

        debug_assert!(
            !context.is_some_and(NixContext::is_empty),
            "BUG: empty context"
        );

        context
    }

    /// Iterates over all context elements.
    /// See [context::NixContext::iter_plain], [context::NixContext::iter_derivation], [context::NixContext::iter_single_outputs].
    pub fn iter_context(&self) -> impl Iterator<Item = &NixContext> {
        self.context().into_iter()
    }

    /// Iterates over "plain" context elements, e.g. sources imported
    /// in the store without more information, i.e. `toFile` or coerced imported paths.
    /// It yields paths to the store.
    pub fn iter_ctx_plain(&self) -> impl Iterator<Item = &str> {
        self.iter_context().flat_map(|context| context.iter_plain())
    }

    /// Iterates over "full derivations" context elements, e.g. something
    /// referring to their `drvPath`, i.e. their full sources and binary closure.
    /// It yields derivation paths.
    pub fn iter_ctx_derivation(&self) -> impl Iterator<Item = &str> {
        self.iter_context()
            .flat_map(|context| context.iter_derivation())
    }

    /// Iterates over "single" context elements, e.g. single derived paths,
    /// or also known as the single output of a given derivation.
    /// The first element of the tuple is the output name
    /// and the second element is the derivation path.
    pub fn iter_ctx_single_outputs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.iter_context()
            .flat_map(|context| context.iter_single_outputs())
    }

    /// Returns whether this Nix string possess a context or not.
    pub fn has_context(&self) -> bool {
        self.context().is_some()
    }

    /// This clears the context of the string, returning the shared `Arc<NixContext>`.
    /// Uses copy-on-write when this `NixString` shares its backing allocation.
    pub(crate) fn take_context_arc(&mut self) -> Option<Arc<NixContext>> {
        let ctx = self.context_arc()?.clone();
        unsafe {
            let rc = NixStringInner::refcount_ref(self.0);
            if rc.load(Ordering::Acquire) == 1 {
                return NixStringInner::context_ptr(self.0).as_mut().unwrap().take();
            }
            *self = Self::new(self.as_bytes(), None);
        }
        Some(ctx)
    }

    /// This clears the context of the string, returning
    /// the removed dependency tracking information.
    pub fn take_context(&mut self) -> Option<Box<NixContext>> {
        self.take_context_arc()
            .map(|arc| Box::new(Arc::unwrap_or_clone(arc)))
    }

    /// This clears the context of that string, losing
    /// all dependency tracking information.
    pub fn clear_context(&mut self) {
        let _ = self.take_context();
    }

    pub fn chars(&self) -> Chars<'_> {
        self.as_bstr().chars()
    }
}

fn nix_escape_char(ch: char, next: Option<&char>) -> Option<&'static str> {
    match (ch, next) {
        ('\\', _) => Some("\\\\"),
        ('"', _) => Some("\\\""),
        ('\n', _) => Some("\\n"),
        ('\t', _) => Some("\\t"),
        ('\r', _) => Some("\\r"),
        ('$', Some('{')) => Some("\\$"),
        _ => None,
    }
}

/// Return true if this string is a keyword -- character strings
/// which lexically match the "identifier" production but are not
/// parsed as identifiers.  See also cppnix commit
/// b72bc4a972fe568744d98b89d63adcd504cb586c.
fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "if" | "then" | "else" | "assert" | "with" | "let" | "in" | "rec" | "inherit"
    )
}

/// Return true if this string can be used as an identifier in Nix.
fn is_valid_nix_identifier(s: &str) -> bool {
    // adapted from rnix-parser's tokenizer.rs
    let mut chars = s.chars();
    match chars.next() {
        Some('a'..='z' | 'A'..='Z' | '_') => (),
        _ => return false,
    }
    for c in chars {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' | '\'' => (),
            _ => return false,
        }
    }
    true
}

/// Escape a Nix string for display, as most user-visible representation
/// are escaped strings.
///
/// Note that this does not add the outer pair of surrounding quotes.
fn nix_escape_string(input: &str) -> Cow<'_, str> {
    let mut iter = input.char_indices().peekable();

    while let Some((i, c)) = iter.next() {
        if let Some(esc) = nix_escape_char(c, iter.peek().map(|(_, c)| c)) {
            let mut escaped = String::with_capacity(input.len());
            escaped.push_str(&input[..i]);
            escaped.push_str(esc);

            // In theory we calculate how many bytes it takes to represent `esc`
            // in UTF-8 and use that for the offset. It is, however, safe to
            // assume that to be 1, as all characters that can be escaped in a
            // Nix string are ASCII.
            let mut inner_iter = input[i + 1..].chars().peekable();
            while let Some(c) = inner_iter.next() {
                match nix_escape_char(c, inner_iter.peek()) {
                    Some(esc) => escaped.push_str(esc),
                    None => escaped.push(c),
                }
            }

            return Cow::Owned(escaped);
        }
    }

    Cow::Borrowed(input)
}

impl Display for NixString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("\"")?;
        f.write_str(&nix_escape_string(&self.to_str_lossy()))?;
        f.write_str("\"")
    }
}

#[cfg(all(test, feature = "arbitrary"))]
mod tests {
    use test_strategy::proptest;

    use super::*;

    use crate::properties::{eq_laws, hash_laws, ord_laws};

    #[test]
    fn size() {
        assert_eq!(std::mem::size_of::<NixString>(), 8);
    }

    #[test]
    #[cfg(not(feature = "no_leak"))]
    fn test_interner_growth() {
        let s1 = NixString::from("test_string");
        for i in 0..1000 {
            let _ = NixString::from(format!("str_{i}"));
        }
        let s2 = NixString::from("test_string");
        assert_eq!(
            s1.0, s2.0,
            "Interned strings must share pointer after map growth"
        );
    }

    #[proptest]
    fn clone_strings(s: NixString) {
        drop(s.clone())
    }

    eq_laws!(NixString);
    hash_laws!(NixString);
    ord_laws!(NixString);
}
