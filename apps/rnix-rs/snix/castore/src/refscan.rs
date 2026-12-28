//! Simple scanner for non-overlapping, known references of Nix store paths in a
//! given string.
//!
//! This is used for determining build references (see
//! //snix/eval/docs/build-references.md for more details).
//!
//! The scanner itself is using the Wu-Manber string-matching algorithm, using
//! our fork of the `wu-manber` crate.
use pin_project_lite::pin_project;
use rustc_hash::FxHashMap;
use std::collections::BTreeSet;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, fence};
use std::task::{Poll, ready};
use tokio::io::{AsyncBufRead, AsyncRead, ReadBuf};
use wu_manber::TwoByteWM;

/// Membership table for the Nix base32 alphabet (`0123456789abcdfghijklmnpqrsvwxyz`).
const IS_NIXBASE32: [bool; 256] = {
    let mut table = [false; 256];
    let alphabet = b"0123456789abcdfghijklmnpqrsvwxyz";
    let mut i = 0;
    while i < alphabet.len() {
        table[alphabet[i] as usize] = true;
        i += 1;
    }
    table
};

/// AVX2 low-nibble classification LUT for `IS_NIXBASE32`.
/// Bit 0: `0x30..=0x39`, Bit 1: `0x61..=0x6e \ {'e'}`, Bit 2: `0x70..=0x7a \ {'t','u'}`.
#[cfg(any(target_arch = "x86_64", test))]
const NIXBASE32_LO_LUT: [u8; 16] = {
    let mut lut = [0u8; 16];
    let mut lo = 0usize;
    while lo < 16 {
        let mut mask = 0u8;
        if IS_NIXBASE32[0x30 | lo] {
            mask |= 1;
        }
        if IS_NIXBASE32[0x60 | lo] {
            mask |= 2;
        }
        if IS_NIXBASE32[0x70 | lo] {
            mask |= 4;
        }
        lut[lo] = mask;
        lo += 1;
    }
    lut
};

/// AVX2 high-nibble classification LUT for `IS_NIXBASE32`.
#[cfg(any(target_arch = "x86_64", test))]
const NIXBASE32_HI_LUT: [u8; 16] = {
    let mut lut = [0u8; 16];
    lut[0x3] = 1;
    lut[0x6] = 2;
    lut[0x7] = 4;
    lut
};

/// Specialized O(N / 32) matcher for sets of 32-byte nixbase32 store-path digests.
///
/// Exploits the alphabet structure: any byte outside `Σ_32` invalidates all 32-byte windows
/// crossing it, allowing 32-byte SIMD/scalar jumps independent of the number of needles `r`.
/// Maximal `Σ_32`-runs of length >= 32 are checked per window via an O(1) trailing-`u64` hash table.
struct NixBase32Matcher {
    entries: Vec<([u8; 32], u32)>,
    buckets: FxHashMap<u64, (u32, u32)>,
}

impl NixBase32Matcher {
    fn try_new<P: AsRef<[u8]>>(candidates: &[P]) -> Option<Self> {
        if candidates.is_empty() || candidates.len() > u32::MAX as usize {
            return None;
        }
        let mut entries = Vec::with_capacity(candidates.len());
        for (idx, c) in candidates.iter().enumerate() {
            let bytes = c.as_ref();
            if bytes.len() != 32 || !bytes.iter().all(|&b| IS_NIXBASE32[b as usize]) {
                return None;
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(bytes);
            entries.push((arr, idx as u32));
        }

        let tail_key = |b: &[u8; 32]| -> u64 {
            let mut k = [0u8; 8];
            k.copy_from_slice(&b[24..32]);
            u64::from_le_bytes(k)
        };
        entries.sort_unstable_by_key(|(b, _)| tail_key(b));

        let mut buckets: FxHashMap<u64, (u32, u32)> = FxHashMap::default();
        let mut i = 0usize;
        while i < entries.len() {
            let k = tail_key(&entries[i].0);
            let mut j = i + 1;
            while j < entries.len() && tail_key(&entries[j].0) == k {
                j += 1;
            }
            buckets.insert(k, (i as u32, j as u32));
            i = j;
        }

        Some(Self { entries, buckets })
    }

    #[inline]
    fn check_run(&self, run: &[u8], on_match: &mut impl FnMut(usize)) {
        if run.len() < 32 {
            return;
        }
        let last_start = run.len() - 32;
        for w in 0..=last_start {
            let window = &run[w..w + 32];
            let mut key_bytes = [0u8; 8];
            key_bytes.copy_from_slice(&window[24..32]);
            let key = u64::from_le_bytes(key_bytes);
            if let Some(&(start, end)) = self.buckets.get(&key) {
                for &(ref needle, pat_idx) in &self.entries[start as usize..end as usize] {
                    if window == needle.as_slice() {
                        on_match(pat_idx as usize);
                    }
                }
            }
        }
    }

    fn scan(&self, haystack: &[u8], mut on_match: impl FnMut(usize)) {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability verified above.
            unsafe {
                self.scan_avx2(haystack, &mut on_match);
            }
            return;
        }
        self.scan_scalar(haystack, &mut on_match);
    }

    fn scan_scalar(&self, haystack: &[u8], on_match: &mut impl FnMut(usize)) {
        let len = haystack.len();
        let mut min_start = 0usize;
        while min_start + 32 <= len {
            let pos = min_start + 31;
            if !IS_NIXBASE32[haystack[pos] as usize] {
                min_start = pos + 1;
                continue;
            }
            // Walk backward to locate the rightmost invalid byte in [min_start, pos).
            let mut j = pos;
            let mut invalid = None;
            while j > min_start {
                j -= 1;
                if !IS_NIXBASE32[haystack[j] as usize] {
                    invalid = Some(j);
                    break;
                }
            }
            if let Some(inv_idx) = invalid {
                min_start = inv_idx + 1;
                continue;
            }
            let mut end = pos + 1;
            while end < len && IS_NIXBASE32[haystack[end] as usize] {
                end += 1;
            }
            self.check_run(&haystack[min_start..end], on_match);
            min_start = end + 1;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn scan_avx2(&self, haystack: &[u8], on_match: &mut impl FnMut(usize)) {
        use std::arch::x86_64::*;

        let len = haystack.len();
        let mut lo_lut_arr = [0u8; 32];
        lo_lut_arr[..16].copy_from_slice(&NIXBASE32_LO_LUT);
        lo_lut_arr[16..].copy_from_slice(&NIXBASE32_LO_LUT);
        let mut hi_lut_arr = [0u8; 32];
        hi_lut_arr[..16].copy_from_slice(&NIXBASE32_HI_LUT);
        hi_lut_arr[16..].copy_from_slice(&NIXBASE32_HI_LUT);

        let lo_lut = unsafe { _mm256_loadu_si256(lo_lut_arr.as_ptr() as *const __m256i) };
        let hi_lut = unsafe { _mm256_loadu_si256(hi_lut_arr.as_ptr() as *const __m256i) };
        let low_mask = _mm256_set1_epi8(0x0f);
        let zero = _mm256_setzero_si256();

        let invalid_mask_at = |ptr: *const u8| -> u32 {
            let chunk = unsafe { _mm256_loadu_si256(ptr as *const __m256i) };
            let lo = _mm256_and_si256(chunk, low_mask);
            let hi = _mm256_and_si256(_mm256_srli_epi16(chunk, 4), low_mask);
            let lo_cls = _mm256_shuffle_epi8(lo_lut, lo);
            let hi_cls = _mm256_shuffle_epi8(hi_lut, hi);
            let both = _mm256_and_si256(lo_cls, hi_cls);
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(both, zero)) as u32
        };

        let mut min_start = 0usize;
        while min_start + 32 <= len {
            let inv = invalid_mask_at(unsafe { haystack.as_ptr().add(min_start) });
            if inv != 0 {
                min_start += 32 - inv.leading_zeros() as usize;
                continue;
            }
            let mut end = min_start + 32;
            while end + 32 <= len {
                let inv_ext = invalid_mask_at(unsafe { haystack.as_ptr().add(end) });
                if inv_ext != 0 {
                    end += inv_ext.trailing_zeros() as usize;
                    break;
                }
                end += 32;
            }
            if end < len && IS_NIXBASE32[haystack[end] as usize] {
                while end < len && IS_NIXBASE32[haystack[end] as usize] {
                    end += 1;
                }
            }
            self.check_run(&haystack[min_start..end], on_match);
            min_start = end + 1;
        }
    }
}

enum Searcher {
    NixBase32(NixBase32Matcher),
    WuManber(TwoByteWM),
}

/// A searcher that incapsulates the candidates and the matcher automaton.
/// This is separate from the scanner because we need to look for the same
/// pattern in multiple outputs and don't want to pay the price of constructing
/// the searcher for each build output.
pub struct ReferencePatternInner<P> {
    candidates: Vec<P>,
    longest_candidate: usize,
    searcher: Option<Searcher>,
}

#[derive(Clone)]
pub struct ReferencePattern<P> {
    inner: Arc<ReferencePatternInner<P>>,
}

impl<P> ReferencePattern<P> {
    pub fn candidates(&self) -> &[P] {
        &self.inner.candidates
    }

    pub fn longest_candidate(&self) -> usize {
        self.inner.longest_candidate
    }
}

impl<P: AsRef<[u8]>> ReferencePattern<P> {
    /// Construct a new `ReferencePattern` that knows how to scan for the given
    /// candidates.
    pub fn new(candidates: Vec<P>) -> Self {
        let searcher = if candidates.is_empty() {
            None
        } else if let Some(b32) = NixBase32Matcher::try_new(&candidates) {
            Some(Searcher::NixBase32(b32))
        } else {
            Some(Searcher::WuManber(TwoByteWM::new(&candidates)))
        };
        let longest_candidate = candidates.iter().fold(0, |v, c| v.max(c.as_ref().len()));

        ReferencePattern {
            inner: Arc::new(ReferencePatternInner {
                searcher,
                candidates,
                longest_candidate,
            }),
        }
    }
}

impl<P> From<Vec<P>> for ReferencePattern<P>
where
    P: AsRef<[u8]>,
{
    fn from(candidates: Vec<P>) -> Self {
        Self::new(candidates)
    }
}

/// Represents a "primed" reference scanner with an automaton that knows the set
/// of bytes patterns to scan for.
pub struct ReferenceScanner<P> {
    pattern: ReferencePattern<P>,
    matches: Vec<AtomicBool>,
    remaining: AtomicUsize,
}

impl<P: AsRef<[u8]>> ReferenceScanner<P> {
    /// Construct a new `ReferenceScanner` that knows how to scan for the given
    /// candidate bytes patterns.
    pub fn new<IP: Into<ReferencePattern<P>>>(pattern: IP) -> Self {
        let pattern = pattern.into();
        let count = pattern.candidates().len();
        let mut matches = Vec::with_capacity(count);
        for _ in 0..count {
            matches.push(AtomicBool::new(false));
        }
        ReferenceScanner {
            pattern,
            matches,
            remaining: AtomicUsize::new(count),
        }
    }

    /// Returns `true` when every candidate pattern has already been observed.
    #[inline]
    pub fn all_matched(&self) -> bool {
        self.remaining.load(Ordering::Relaxed) == 0
    }

    /// Scan the given buffer for all matches and collect them in the scanner.
    pub fn scan<S: AsRef<[u8]>>(&self, haystack: S) {
        if self.all_matched() {
            return;
        }
        let haystack = haystack.as_ref();
        if haystack.len() < self.pattern.longest_candidate() {
            return;
        }

        if let Some(searcher) = &self.pattern.inner.searcher {
            let mark = |pat_idx: usize| {
                let slot = &self.matches[pat_idx];
                if !slot.load(Ordering::Relaxed) && !slot.swap(true, Ordering::Release) {
                    self.remaining.fetch_sub(1, Ordering::Relaxed);
                }
            };
            match searcher {
                Searcher::NixBase32(m) => m.scan(haystack, mark),
                Searcher::WuManber(wm) => {
                    for mat in wm.find(haystack) {
                        mark(mat.pat_idx);
                    }
                }
            }
        }
    }

    pub fn pattern(&self) -> &ReferencePattern<P> {
        &self.pattern
    }

    pub fn matches(&self) -> Vec<bool> {
        fence(Ordering::Acquire);
        self.matches
            .iter()
            .map(|m| m.load(Ordering::Relaxed))
            .collect()
    }

    pub fn candidate_matches(&self) -> impl Iterator<Item = &P> {
        let candidates = self.pattern.candidates();
        fence(Ordering::Acquire);
        Iterator::zip(candidates.iter(), self.matches.iter())
            .filter_map(|(candidate, found)| found.load(Ordering::Relaxed).then_some(candidate))
    }
}

impl<P: Clone + Ord + AsRef<[u8]>> ReferenceScanner<P> {
    /// Finalise the reference scanner and return the resulting matches.
    pub fn finalise(self) -> BTreeSet<P> {
        self.candidate_matches().cloned().collect()
    }
}

const DEFAULT_BUF_SIZE: usize = 8 * 1024;

pin_project! {
    pub struct ReferenceReader<'a, P, R> {
        scanner: &'a ReferenceScanner<P>,
        buffer: Vec<u8>,
        consumed: usize,
        #[pin]
        reader: R,
    }
}

impl<'a, P, R> ReferenceReader<'a, P, R>
where
    P: AsRef<[u8]>,
{
    pub fn new(scanner: &'a ReferenceScanner<P>, reader: R) -> Self {
        Self::with_capacity(DEFAULT_BUF_SIZE, scanner, reader)
    }

    pub fn with_capacity(capacity: usize, scanner: &'a ReferenceScanner<P>, reader: R) -> Self {
        // If capacity is not at least as long as longest_candidate we can't do a scan
        let capacity = capacity.max(scanner.pattern().longest_candidate());
        ReferenceReader {
            scanner,
            buffer: Vec::with_capacity(capacity),
            consumed: 0,
            reader,
        }
    }
}

impl<P, R> AsyncRead for ReferenceReader<'_, P, R>
where
    R: AsyncRead,
    P: AsRef<[u8]>,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let internal_buf = ready!(self.as_mut().poll_fill_buf(cx))?;
        let amt = buf.remaining().min(internal_buf.len());
        buf.put_slice(&internal_buf[..amt]);
        self.consume(amt);
        Poll::Ready(Ok(()))
    }
}

impl<P, R> AsyncBufRead for ReferenceReader<'_, P, R>
where
    R: AsyncRead,
    P: AsRef<[u8]>,
{
    fn poll_fill_buf(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<&[u8]>> {
        #[allow(clippy::manual_saturating_arithmetic)] // for clarity
        let overlap = self
            .scanner
            .pattern
            .longest_candidate()
            .checked_sub(1)
            // If this overflows (longest_candidate = 0), that means there are no needles,
            // so there is no need to have any overlap
            .unwrap_or(0);
        let mut this = self.project();
        // Still data in buffer
        if *this.consumed < this.buffer.len() {
            return Poll::Ready(Ok(&this.buffer[*this.consumed..]));
        }
        // We need to copy last `overlap` bytes to front to deal with references that overlap reads
        if *this.consumed > overlap {
            let start = this.buffer.len() - overlap;
            this.buffer.copy_within(start.., 0);
            this.buffer.truncate(overlap);
            *this.consumed = overlap;
        }
        // Read at least until self.buffer.len() > overlap so we can do one scan
        loop {
            let filled = {
                let mut buf = ReadBuf::uninit(this.buffer.spare_capacity_mut());
                ready!(this.reader.as_mut().poll_read(cx, &mut buf))?;
                buf.filled().len()
            };
            // SAFETY: We just read `filled` amount of data above
            unsafe {
                this.buffer.set_len(filled + this.buffer.len());
            }
            if filled == 0 || this.buffer.len() > overlap {
                break;
            }
        }

        #[allow(clippy::needless_borrows_for_generic_args)] // misfiring lint (breaks code below)
        this.scanner.scan(&this.buffer);

        Poll::Ready(Ok(&this.buffer[*this.consumed..]))
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        debug_assert!(self.consumed + amt <= self.buffer.len());
        let this = self.project();
        *this.consumed += amt;
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use tokio::io::AsyncReadExt as _;
    use tokio_test::io::Builder;

    use super::*;

    // The actual derivation of `nixpkgs.hello`.
    const HELLO_DRV: &str = r#"Derive([("out","/nix/store/33l4p0pn0mybmqzaxfkpppyh7vx1c74p-hello-2.12.1","","")],[("/nix/store/6z1jfnqqgyqr221zgbpm30v91yfj3r45-bash-5.1-p16.drv",["out"]),("/nix/store/ap9g09fxbicj836zm88d56dn3ff4clxl-stdenv-linux.drv",["out"]),("/nix/store/pf80kikyxr63wrw56k00i1kw6ba76qik-hello-2.12.1.tar.gz.drv",["out"])],["/nix/store/9krlzvny65gdc8s7kpb6lkx8cd02c25b-default-builder.sh"],"x86_64-linux","/nix/store/4xw8n979xpivdc46a9ndcvyhwgif00hz-bash-5.1-p16/bin/bash",["-e","/nix/store/9krlzvny65gdc8s7kpb6lkx8cd02c25b-default-builder.sh"],[("buildInputs",""),("builder","/nix/store/4xw8n979xpivdc46a9ndcvyhwgif00hz-bash-5.1-p16/bin/bash"),("cmakeFlags",""),("configureFlags",""),("depsBuildBuild",""),("depsBuildBuildPropagated",""),("depsBuildTarget",""),("depsBuildTargetPropagated",""),("depsHostHost",""),("depsHostHostPropagated",""),("depsTargetTarget",""),("depsTargetTargetPropagated",""),("doCheck","1"),("doInstallCheck",""),("mesonFlags",""),("name","hello-2.12.1"),("nativeBuildInputs",""),("out","/nix/store/33l4p0pn0mybmqzaxfkpppyh7vx1c74p-hello-2.12.1"),("outputs","out"),("patches",""),("pname","hello"),("propagatedBuildInputs",""),("propagatedNativeBuildInputs",""),("src","/nix/store/pa10z4ngm0g83kx9mssrqzz30s84vq7k-hello-2.12.1.tar.gz"),("stdenv","/nix/store/cp65c8nk29qq5cl1wyy5qyw103cwmax7-stdenv-linux"),("strictDeps",""),("system","x86_64-linux"),("version","2.12.1")])"#;

    #[test]
    fn test_no_patterns() {
        let scanner: ReferenceScanner<String> = ReferenceScanner::new(vec![]);

        scanner.scan(HELLO_DRV);

        let result = scanner.finalise();

        assert_eq!(result.len(), 0);
    }

    #[test]
    fn test_single_match() {
        let scanner = ReferenceScanner::new(vec![
            "/nix/store/4xw8n979xpivdc46a9ndcvyhwgif00hz-bash-5.1-p16".to_string(),
        ]);
        scanner.scan(HELLO_DRV);

        let result = scanner.finalise();

        assert_eq!(result.len(), 1);
        assert!(result.contains("/nix/store/4xw8n979xpivdc46a9ndcvyhwgif00hz-bash-5.1-p16"));
    }

    #[test]
    fn test_multiple_matches() {
        let candidates = vec![
            // these exist in the drv:
            "/nix/store/33l4p0pn0mybmqzaxfkpppyh7vx1c74p-hello-2.12.1".to_string(),
            "/nix/store/pf80kikyxr63wrw56k00i1kw6ba76qik-hello-2.12.1.tar.gz.drv".to_string(),
            "/nix/store/cp65c8nk29qq5cl1wyy5qyw103cwmax7-stdenv-linux".to_string(),
            // this doesn't:
            "/nix/store/fn7zvafq26f0c8b17brs7s95s10ibfzs-emacs-28.2.drv".to_string(),
        ];

        let scanner = ReferenceScanner::new(candidates.clone());
        scanner.scan(HELLO_DRV);

        let result = scanner.finalise();
        assert_eq!(result.len(), 3);

        for c in candidates[..3].iter() {
            assert!(result.contains(c));
        }
    }

    #[rstest]
    #[case::normal(8096, 8096)]
    #[case::small_capacity(8096, 1)]
    #[case::small_read(1, 8096)]
    #[case::all_small(1, 1)]
    #[tokio::test]
    async fn test_reference_reader(#[case] chunk_size: usize, #[case] capacity: usize) {
        let candidates = vec![
            // these exist in the drv:
            "33l4p0pn0mybmqzaxfkpppyh7vx1c74p",
            "pf80kikyxr63wrw56k00i1kw6ba76qik",
            "cp65c8nk29qq5cl1wyy5qyw103cwmax7",
            // this doesn't:
            "fn7zvafq26f0c8b17brs7s95s10ibfzs",
        ];
        let pattern = ReferencePattern::new(candidates.clone());
        let scanner = ReferenceScanner::new(pattern);
        let mut mock = Builder::new();
        for c in HELLO_DRV.as_bytes().chunks(chunk_size) {
            mock.read(c);
        }
        let mock = mock.build();
        let mut reader = ReferenceReader::with_capacity(capacity, &scanner, mock);
        let mut s = String::new();
        reader.read_to_string(&mut s).await.unwrap();
        assert_eq!(s, HELLO_DRV);

        let result = scanner.finalise();
        assert_eq!(result.len(), 3);

        for c in candidates[..3].iter() {
            assert!(result.contains(c));
        }
    }

    #[tokio::test]
    async fn test_reference_reader_no_patterns() {
        let pattern = ReferencePattern::new(Vec::<&str>::new());
        let scanner = ReferenceScanner::new(pattern);
        let mut mock = Builder::new();
        mock.read(HELLO_DRV.as_bytes());
        let mock = mock.build();
        let mut reader = ReferenceReader::new(&scanner, mock);
        let mut s = String::new();
        reader.read_to_string(&mut s).await.unwrap();
        assert_eq!(s, HELLO_DRV);

        let result = scanner.finalise();
        assert_eq!(result.len(), 0);
    }

    #[test]
    fn test_avx2_nibble_lut_matches_is_nixbase32_all_bytes() {
        for b in 0u16..=255 {
            let lo = (b & 0x0f) as usize;
            let hi = ((b >> 4) & 0x0f) as usize;
            let lut_hit = (NIXBASE32_LO_LUT[lo] & NIXBASE32_HI_LUT[hi]) != 0;
            assert_eq!(lut_hit, IS_NIXBASE32[b as usize], "mismatch for byte 0x{b:02x}");
        }
    }

    #[test]
    fn test_nixbase32_matcher_overlap_dense_and_1500_needles() {
        let alphabet = b"0123456789abcdfghijklmnpqrsvwxyz";
        let mut needles: Vec<String> = Vec::with_capacity(1500);
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..1498 {
            let mut s = [0u8; 32];
            for ch in &mut s {
                *ch = alphabet[(next_u64() as usize) & 31];
            }
            needles.push(String::from_utf8(s.to_vec()).unwrap());
        }
        // Add two overlapping needles inside a dense nixbase32 run.
        let overlap_a = "0123456789abcdfghijklmnpqrsvwxyz".to_string();
        let overlap_b = "123456789abcdfghijklmnpqrsvwxyz0".to_string();
        needles.push(overlap_a.clone());
        needles.push(overlap_b.clone());

        let mut hay = Vec::with_capacity(64 * 1024);
        for _ in 0..(48 * 1024) {
            hay.push((next_u64() & 0xff) as u8);
        }
        // Insert a dense run containing overlap_a + overlap_b.
        hay.extend_from_slice(b"/nix/store/");
        hay.extend_from_slice(b"0123456789abcdfghijklmnpqrsvwxyz0");
        hay.extend_from_slice(b"-pkg\n");
        // Insert 5 random needles separated by punctuation & at the very end.
        let planted = [0usize, 17, 777, 1234, 1497];
        for (k, &idx) in planted.iter().enumerate() {
            hay.extend_from_slice(needles[idx].as_bytes());
            if k + 1 < planted.len() {
                hay.push(b'!');
            }
        }

        let scanner = ReferenceScanner::new(ReferencePattern::new(needles.clone()));
        scanner.scan(&hay);
        let got = scanner.matches();

        for (idx, needle) in needles.iter().enumerate() {
            let expected = hay.windows(32).any(|w| w == needle.as_bytes());
            assert_eq!(got[idx], expected, "mismatch for needle {idx} ({needle})");
        }
        assert!(got[1498] && got[1499]);
        for &idx in &planted {
            assert!(got[idx]);
        }

        // Verify scalar matcher gives identical results.
        let b32 = NixBase32Matcher::try_new(&needles).expect("must use NixBase32Matcher");
        let mut scalar_got = vec![false; needles.len()];
        b32.scan_scalar(&hay, &mut |i| scalar_got[i] = true);
        assert_eq!(scalar_got, got);

        // Verify early termination when all patterns are matched.
        let small = vec![overlap_a.clone(), overlap_b.clone()];
        let s2 = ReferenceScanner::new(ReferencePattern::new(small));
        assert!(!s2.all_matched());
        s2.scan(b"0123456789abcdfghijklmnpqrsvwxyz0");
        assert!(s2.all_matched());
    }
}
