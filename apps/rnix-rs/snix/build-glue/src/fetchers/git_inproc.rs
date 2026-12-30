//! In-process read-only Git repository inspector for fast local/dirty flake evaluation.
//!
//! Reads `.git/HEAD`, refs/`packed-refs`, loose & v2 packed objects (including `OFS_DELTA`
//! and `REF_DELTA`), `.git/index` (v2/v3/v4 + `TREE` extension), and performs a single-pass
//! parallel worktree stat/racy-git check without spawning external `git` processes.
//!
//! Returns `None` on any unsupported repository configuration or format feature so callers
//! fall back cleanly to the `git` CLI.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use nix_compat::nixhash::{HashAlgo, NixHash, NixHashDigester};
use snix_store::nar::is_nix_executable;

const MAX_OBJECT_BYTES: usize = 128 * 1024 * 1024;
const MAX_DELTA_DEPTH: usize = 64;
const IO_BUF_SIZE: usize = 256 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct InProcTrackedEntry {
    pub rel_path: Vec<u8>,
    pub gitlink: bool,
    pub symlink: bool,
    pub regular: bool,
    pub exists: bool,
    pub executable: bool,
    pub size: u64,
    pub symlink_target: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub(crate) struct InProcGitSnapshot {
    pub head_rev: String,
    pub tree_oid: String,
    pub head_commit_time: i64,
    pub rev_count: i64,
    pub dirty: bool,
    pub max_dirty_mtime: i64,
    pub entries: Vec<InProcTrackedEntry>,
}

#[inline]
fn sha1_git_object(kind: &str, body: &[u8]) -> [u8; 20] {
    let mut d = NixHashDigester::new(HashAlgo::Sha1);
    d.update(format!("{kind} {}\0", body.len()).as_bytes());
    d.update(body);
    match d.finalize() {
        NixHash::Sha1(arr) => arr,
        _ => unreachable!(),
    }
}

#[inline]
fn sha1_git_reader(kind: &str, size: u64, mut reader: impl Read, buf: &mut [u8]) -> Option<[u8; 20]> {
    let mut d = NixHashDigester::new(HashAlgo::Sha1);
    d.update(format!("{kind} {size}\0").as_bytes());
    let mut remaining = size;
    while remaining > 0 {
        let want = buf.len().min(remaining as usize);
        let n = reader.read(&mut buf[..want]).ok()?;
        if n == 0 {
            return None;
        }
        d.update(&buf[..n]);
        remaining -= n as u64;
    }
    // Check file wasn't extended concurrently past `size`
    if reader.read(&mut buf[..1]).ok()? != 0 {
        return None;
    }
    match d.finalize() {
        NixHash::Sha1(arr) => Some(arr),
        _ => unreachable!(),
    }
}

fn hex_to_oid(hex: &str) -> Option<[u8; 20]> {
    let s = hex.trim();
    if s.len() != 40 {
        return None;
    }
    let bytes = data_encoding::HEXLOWER_PERMISSIVE
        .decode(s.as_bytes())
        .ok()?;
    bytes.try_into().ok()
}

fn oid_to_hex(oid: &[u8; 20]) -> String {
    data_encoding::HEXLOWER.encode(oid)
}

// === Pure-Rust RFC 1950 + RFC 1951 (zlib / DEFLATE) decompressor ===

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    #[inline]
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline]
    fn ensure(&mut self, n: u8) -> Option<()> {
        while self.bit_cnt < n {
            let b = *self.data.get(self.byte_pos)?;
            self.byte_pos += 1;
            self.bit_buf |= (b as u64) << self.bit_cnt;
            self.bit_cnt += 8;
        }
        Some(())
    }

    #[inline]
    fn read_bit(&mut self) -> Option<u32> {
        self.ensure(1)?;
        let v = (self.bit_buf & 1) as u32;
        self.bit_buf >>= 1;
        self.bit_cnt -= 1;
        Some(v)
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        self.ensure(n)?;
        let mask = (1u64 << n) - 1;
        let v = (self.bit_buf & mask) as u32;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Some(v)
    }

    #[inline]
    fn align_byte(&mut self) {
        let discard_bytes = (self.bit_cnt / 8) as usize;
        self.byte_pos -= discard_bytes;
        self.bit_buf = 0;
        self.bit_cnt = 0;
    }

    #[inline]
    fn read_aligned_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        self.align_byte();
        let end = self.byte_pos.checked_add(len)?;
        let slice = self.data.get(self.byte_pos..end)?;
        self.byte_pos = end;
        Some(slice)
    }
}

struct HuffTable {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl HuffTable {
    fn build(lengths: &[u8]) -> Option<Self> {
        let mut count = [0u16; 16];
        let mut max_bits = 0usize;
        for &l in lengths {
            if l as usize > 15 {
                return None;
            }
            if l > 0 {
                count[l as usize] += 1;
                max_bits = max_bits.max(l as usize);
            }
        }
        if max_bits == 0 {
            return Some(Self {
                count,
                symbol: Vec::new(),
            });
        }
        let mut left = 1i32;
        for &cnt in &count[1..=max_bits] {
            left <<= 1;
            left -= cnt as i32;
            if left < 0 {
                return None;
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + count[len];
        }
        let total: usize = count[1..].iter().map(|&c| c as usize).sum();
        let mut symbol = vec![0u16; total];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                let idx = offs[l as usize] as usize;
                offs[l as usize] += 1;
                symbol[idx] = sym as u16;
            }
        }
        Some(Self { count, symbol })
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Option<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=15 {
            code |= br.read_bit()? as i32;
            let count = self.count[len] as i32;
            if code - count < first {
                return self.symbol.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        None
    }
}

fn fixed_tables() -> &'static (HuffTable, HuffTable) {
    static FIXED: OnceLock<(HuffTable, HuffTable)> = OnceLock::new();
    FIXED.get_or_init(|| {
        let mut lit_lens = [0u8; 288];
        lit_lens[..=143].fill(8);
        lit_lens[144..=255].fill(9);
        lit_lens[256..=279].fill(7);
        lit_lens[280..=287].fill(8);
        let dist_lens = [5u8; 32];
        (
            HuffTable::build(&lit_lens).unwrap(),
            HuffTable::build(&dist_lens).unwrap(),
        )
    })
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in data.chunks(5552) {
        for &b in chunk {
            s1 += b as u32;
            s2 += s1;
        }
        s1 %= 65521;
        s2 %= 65521;
    }
    (s2 << 16) | s1
}

fn inflate_zlib_prefix(src: &[u8], expected_len: Option<usize>) -> Option<(Vec<u8>, usize)> {
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    const LEN_BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    if src.len() < 6 {
        return None;
    }
    let cmf = src[0];
    let flg = src[1];
    if (cmf & 0x0f) != 8 || (cmf >> 4) > 7 || (flg & 0x20) != 0 {
        return None;
    }
    if u16::from_be_bytes([cmf, flg]) % 31 != 0 {
        return None;
    }

    let mut out = match expected_len {
        Some(n) if n <= MAX_OBJECT_BYTES => Vec::with_capacity(n),
        Some(_) => return None,
        None => Vec::new(),
    };

    let mut br = BitReader::new(&src[2..]);
    loop {
        let bfinal = br.read_bit()?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let hdr = br.read_aligned_bytes(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if (len as u16) ^ 0xffff != nlen {
                    return None;
                }
                if out.len() + len > MAX_OBJECT_BYTES {
                    return None;
                }
                let raw = br.read_aligned_bytes(len)?;
                out.extend_from_slice(raw);
            }
            1 | 2 => {
                let dyn_tables;
                let (lit_tbl, dist_tbl) = if btype == 1 {
                    let ft = fixed_tables();
                    (&ft.0, &ft.1)
                } else {
                    let hlit = br.read_bits(5)? as usize + 257;
                    let hdist = br.read_bits(5)? as usize + 1;
                    let hclen = br.read_bits(4)? as usize + 4;
                    if hlit > 286 || hdist > 30 || hclen > 19 {
                        return None;
                    }
                    let mut cl_lens = [0u8; 19];
                    for i in 0..hclen {
                        cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
                    }
                    let cl_tbl = HuffTable::build(&cl_lens)?;
                    let total = hlit + hdist;
                    let mut lens = Vec::with_capacity(total);
                    while lens.len() < total {
                        let sym = cl_tbl.decode(&mut br)?;
                        match sym {
                            0..=15 => lens.push(sym as u8),
                            16 => {
                                let prev = *lens.last()?;
                                let rep = 3 + br.read_bits(2)? as usize;
                                if lens.len() + rep > total {
                                    return None;
                                }
                                lens.resize(lens.len() + rep, prev);
                            }
                            17 => {
                                let rep = 3 + br.read_bits(3)? as usize;
                                if lens.len() + rep > total {
                                    return None;
                                }
                                lens.resize(lens.len() + rep, 0);
                            }
                            18 => {
                                let rep = 11 + br.read_bits(7)? as usize;
                                if lens.len() + rep > total {
                                    return None;
                                }
                                lens.resize(lens.len() + rep, 0);
                            }
                            _ => return None,
                        }
                    }
                    if lens[256] == 0 {
                        return None;
                    }
                    let lt = HuffTable::build(&lens[..hlit])?;
                    let dt = HuffTable::build(&lens[hlit..])?;
                    dyn_tables = (lt, dt);
                    (&dyn_tables.0, &dyn_tables.1)
                };

                loop {
                    let sym = lit_tbl.decode(&mut br)?;
                    if sym < 256 {
                        if out.len() + 1 > MAX_OBJECT_BYTES {
                            return None;
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let li = (sym as usize).checked_sub(257)?;
                        if li >= LEN_BASE.len() {
                            return None;
                        }
                        let match_len = LEN_BASE[li] + br.read_bits(LEN_EXTRA[li])? as usize;
                        let di = dist_tbl.decode(&mut br)? as usize;
                        if di >= DIST_BASE.len() {
                            return None;
                        }
                        let dist = DIST_BASE[di] + br.read_bits(DIST_EXTRA[di])? as usize;
                        if dist == 0 || dist > out.len() || out.len() + match_len > MAX_OBJECT_BYTES {
                            return None;
                        }
                        out.reserve(match_len);
                        let start = out.len() - dist;
                        if dist >= match_len {
                            out.extend_from_within(start..start + match_len);
                        } else {
                            for i in 0..match_len {
                                let b = out[start + (i % dist)];
                                out.push(b);
                            }
                        }
                    }
                }
            }
            _ => return None,
        }
        if bfinal == 1 {
            break;
        }
    }

    let trailer = br.read_aligned_bytes(4)?;
    let expected_adler = u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    if adler32(&out) != expected_adler {
        return None;
    }
    if let Some(exp) = expected_len
        && out.len() != exp
    {
        return None;
    }
    Some((out, 2 + br.byte_pos))
}

// === Git object store (loose objects + v2 packs) ===

#[derive(Clone, Copy, PartialEq, Eq)]
enum GitObjKind {
    Commit,
    Tree,
    Blob,
    Tag,
}

struct PackFile {
    idx_bytes: Vec<u8>,
    n_objs: usize,
    fanout: [u32; 256],
    sorted_offsets: Vec<u64>,
    pack_data_end: u64,
    pack: File,
}

impl PackFile {
    fn open(idx_path: &Path, pack_path: &Path) -> Option<Self> {
        let idx_bytes = fs::read(idx_path).ok()?;
        if idx_bytes.len() < 8 + 256 * 4 + 40 {
            return None;
        }
        if &idx_bytes[0..8] != b"\xfftOc\x00\x00\x00\x02" {
            return None;
        }
        let mut fanout = [0u32; 256];
        for i in 0..256 {
            let p = 8 + i * 4;
            fanout[i] = u32::from_be_bytes([
                idx_bytes[p],
                idx_bytes[p + 1],
                idx_bytes[p + 2],
                idx_bytes[p + 3],
            ]);
        }
        let n_objs = fanout[255] as usize;
        let min_len = 8 + 256 * 4 + n_objs * (20 + 4 + 4) + 40;
        if idx_bytes.len() < min_len {
            return None;
        }

        let pack = File::open(pack_path).ok()?;
        let pack_meta = pack.metadata().ok()?;
        let pack_len = pack_meta.len();
        if pack_len < 32 {
            return None;
        }
        let mut hdr = [0u8; 12];
        pack.read_exact_at(&mut hdr, 0).ok()?;
        if &hdr[0..8] != b"PACK\x00\x00\x00\x02" {
            return None;
        }
        let pack_objs = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
        if pack_objs != n_objs {
            return None;
        }

        let ofs32_base = 8 + 256 * 4 + n_objs * 24;
        let ofs64_base = ofs32_base + n_objs * 4;
        let mut sorted_offsets = Vec::with_capacity(n_objs);
        for i in 0..n_objs {
            let p = ofs32_base + i * 4;
            let v = u32::from_be_bytes([
                idx_bytes[p],
                idx_bytes[p + 1],
                idx_bytes[p + 2],
                idx_bytes[p + 3],
            ]);
            let off = if (v & 0x8000_0000) == 0 {
                v as u64
            } else {
                let idx64 = (v & 0x7fff_ffff) as usize;
                let p64 = ofs64_base + idx64 * 8;
                let sl = idx_bytes.get(p64..p64 + 8)?;
                u64::from_be_bytes(sl.try_into().ok()?)
            };
            sorted_offsets.push(off);
        }
        sorted_offsets.sort_unstable();

        Some(Self {
            idx_bytes,
            n_objs,
            fanout,
            sorted_offsets,
            pack_data_end: pack_len - 20,
            pack,
        })
    }

    fn find_offset(&self, oid: &[u8; 20]) -> Option<u64> {
        let first = oid[0] as usize;
        let start = if first == 0 { 0 } else { self.fanout[first - 1] as usize };
        let end = self.fanout[first] as usize;
        if start >= end || end > self.n_objs {
            return None;
        }
        let oid_table = 8 + 256 * 4;
        let mut lo = start;
        let mut hi = end;
        let mut found_idx = None;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let p = oid_table + mid * 20;
            let cand = &self.idx_bytes[p..p + 20];
            match cand.cmp(oid.as_slice()) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    found_idx = Some(mid);
                    break;
                }
            }
        }
        let idx = found_idx?;
        let ofs32_base = oid_table + self.n_objs * 24;
        let p = ofs32_base + idx * 4;
        let v = u32::from_be_bytes([
            self.idx_bytes[p],
            self.idx_bytes[p + 1],
            self.idx_bytes[p + 2],
            self.idx_bytes[p + 3],
        ]);
        if (v & 0x8000_0000) == 0 {
            Some(v as u64)
        } else {
            let idx64 = (v & 0x7fff_ffff) as usize;
            let ofs64_base = ofs32_base + self.n_objs * 4;
            let p64 = ofs64_base + idx64 * 8;
            let sl = self.idx_bytes.get(p64..p64 + 8)?;
            Some(u64::from_be_bytes(sl.try_into().ok()?))
        }
    }

    fn read_span(&self, offset: u64) -> Option<Vec<u8>> {
        let pos = self.sorted_offsets.binary_search(&offset).ok()?;
        let next_off = self
            .sorted_offsets
            .get(pos + 1)
            .copied()
            .unwrap_or(self.pack_data_end);
        let len = next_off.checked_sub(offset)? as usize;
        if len > MAX_OBJECT_BYTES {
            return None;
        }
        let mut buf = vec![0u8; len];
        self.pack.read_exact_at(&mut buf, offset).ok()?;
        Some(buf)
    }
}

fn read_pack_varint_header(raw: &[u8]) -> Option<(u8, usize, usize)> {
    let b0 = *raw.first()?;
    let obj_type = (b0 >> 4) & 0x07;
    let mut size = (b0 & 0x0f) as usize;
    let mut shift = 4usize;
    let mut pos = 1usize;
    let mut cur = b0;
    while (cur & 0x80) != 0 {
        cur = *raw.get(pos)?;
        pos += 1;
        size |= ((cur & 0x7f) as usize).checked_shl(shift as u32)?;
        shift += 7;
    }
    Some((obj_type, size, pos))
}

fn read_ofs_delta_dist(raw: &[u8]) -> Option<(u64, usize)> {
    let mut pos = 0usize;
    let mut c = *raw.get(pos)?;
    pos += 1;
    let mut ofs = (c & 0x7f) as u64;
    while (c & 0x80) != 0 {
        ofs = ofs.checked_add(1)?;
        c = *raw.get(pos)?;
        pos += 1;
        ofs = (ofs << 7) | (c & 0x7f) as u64;
    }
    Some((ofs, pos))
}

fn read_delta_size_varint(data: &[u8], pos: &mut usize) -> Option<usize> {
    let mut val = 0usize;
    let mut shift = 0u32;
    loop {
        let b = *data.get(*pos)?;
        *pos += 1;
        val |= ((b & 0x7f) as usize).checked_shl(shift)?;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
}

fn apply_git_delta(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let src_len = read_delta_size_varint(delta, &mut pos)?;
    if src_len != base.len() {
        return None;
    }
    let dst_len = read_delta_size_varint(delta, &mut pos)?;
    if dst_len > MAX_OBJECT_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(dst_len);
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if (cmd & 0x80) != 0 {
            let mut cp_off = 0usize;
            let mut cp_size = 0usize;
            if (cmd & 0x01) != 0 {
                cp_off |= *delta.get(pos)? as usize;
                pos += 1;
            }
            if (cmd & 0x02) != 0 {
                cp_off |= (*delta.get(pos)? as usize) << 8;
                pos += 1;
            }
            if (cmd & 0x04) != 0 {
                cp_off |= (*delta.get(pos)? as usize) << 16;
                pos += 1;
            }
            if (cmd & 0x08) != 0 {
                cp_off |= (*delta.get(pos)? as usize) << 24;
                pos += 1;
            }
            if (cmd & 0x10) != 0 {
                cp_size |= *delta.get(pos)? as usize;
                pos += 1;
            }
            if (cmd & 0x20) != 0 {
                cp_size |= (*delta.get(pos)? as usize) << 8;
                pos += 1;
            }
            if (cmd & 0x40) != 0 {
                cp_size |= (*delta.get(pos)? as usize) << 16;
                pos += 1;
            }
            if cp_size == 0 {
                cp_size = 0x10000;
            }
            let end = cp_off.checked_add(cp_size)?;
            out.extend_from_slice(base.get(cp_off..end)?);
        } else if cmd != 0 {
            let len = cmd as usize;
            let end = pos + len;
            out.extend_from_slice(delta.get(pos..end)?);
            pos = end;
        } else {
            return None;
        }
    }
    if out.len() != dst_len {
        return None;
    }
    Some(out)
}

struct GitObjectStore {
    objects_dir: PathBuf,
    packs: OnceLock<Vec<PackFile>>,
}

impl GitObjectStore {
    fn new(git_dir: &Path) -> Self {
        Self {
            objects_dir: git_dir.join("objects"),
            packs: OnceLock::new(),
        }
    }

    fn load_packs(&self) -> &[PackFile] {
        self.packs.get_or_init(|| {
            let mut packs = Vec::new();
            let pack_dir = self.objects_dir.join("pack");
            let Ok(rd) = fs::read_dir(&pack_dir) else {
                return packs;
            };
            let mut idxs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
                .collect();
            idxs.sort();
            for idx_path in idxs {
                let pack_path = idx_path.with_extension("pack");
                if let Some(pf) = PackFile::open(&idx_path, &pack_path) {
                    packs.push(pf);
                }
            }
            packs
        })
    }

    fn read_loose(&self, oid: &[u8; 20]) -> Option<(GitObjKind, Vec<u8>)> {
        let hex = oid_to_hex(oid);
        let obj_path = self.objects_dir.join(&hex[..2]).join(&hex[2..]);
        let compressed = fs::read(obj_path).ok()?;
        let (raw, _) = inflate_zlib_prefix(&compressed, None)?;
        let nul = raw.iter().position(|&b| b == 0)?;
        let hdr = std::str::from_utf8(&raw[..nul]).ok()?;
        let (kind_str, len_str) = hdr.split_once(' ')?;
        let expected_len: usize = len_str.parse().ok()?;
        let body = &raw[nul + 1..];
        if body.len() != expected_len {
            return None;
        }
        let kind = match kind_str {
            "commit" => GitObjKind::Commit,
            "tree" => GitObjKind::Tree,
            "blob" => GitObjKind::Blob,
            "tag" => GitObjKind::Tag,
            _ => return None,
        };
        Some((kind, body.to_vec()))
    }

    fn read_pack_at(
        &self,
        pack: &PackFile,
        offset: u64,
        depth: usize,
    ) -> Option<(GitObjKind, Vec<u8>)> {
        if depth > MAX_DELTA_DEPTH {
            return None;
        }
        let span = pack.read_span(offset)?;
        let (obj_type, size, mut pos) = read_pack_varint_header(&span)?;
        match obj_type {
            1..=4 => {
                let (data, _) = inflate_zlib_prefix(&span[pos..], Some(size))?;
                let kind = match obj_type {
                    1 => GitObjKind::Commit,
                    2 => GitObjKind::Tree,
                    3 => GitObjKind::Blob,
                    4 => GitObjKind::Tag,
                    _ => unreachable!(),
                };
                Some((kind, data))
            }
            6 => {
                let (back_ofs, adv) = read_ofs_delta_dist(&span[pos..])?;
                pos += adv;
                let base_offset = offset.checked_sub(back_ofs)?;
                let (delta, _) = inflate_zlib_prefix(&span[pos..], Some(size))?;
                let (kind, base) = self.read_pack_at(pack, base_offset, depth + 1)?;
                let resolved = apply_git_delta(&base, &delta)?;
                Some((kind, resolved))
            }
            7 => {
                let base_oid: [u8; 20] = span.get(pos..pos + 20)?.try_into().ok()?;
                pos += 20;
                let (delta, _) = inflate_zlib_prefix(&span[pos..], Some(size))?;
                let (kind, base) = self.read_object_depth(&base_oid, depth + 1)?;
                let resolved = apply_git_delta(&base, &delta)?;
                Some((kind, resolved))
            }
            _ => None,
        }
    }

    fn read_object_depth(&self, oid: &[u8; 20], depth: usize) -> Option<(GitObjKind, Vec<u8>)> {
        if depth > MAX_DELTA_DEPTH {
            return None;
        }
        if let Some(res) = self.read_loose(oid) {
            return Some(res);
        }
        for pack in self.load_packs() {
            if let Some(off) = pack.find_offset(oid) {
                return self.read_pack_at(pack, off, depth);
            }
        }
        None
    }

    fn read_object(&self, oid: &[u8; 20]) -> Option<(GitObjKind, Vec<u8>)> {
        self.read_object_depth(oid, 0)
    }
}

// === Refs, config, commits, trees, and index parser ===

fn parse_packed_ref(git_dir: &Path, ref_name: &str) -> Option<[u8; 20]> {
    let packed = fs::read_to_string(git_dir.join("packed-refs")).ok()?;
    for line in packed.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        if let Some((oid_s, name)) = trimmed.split_once(' ')
            && name == ref_name
        {
            return hex_to_oid(oid_s);
        }
    }
    None
}

fn resolve_head_oid(git_dir: &Path) -> Option<[u8; 20]> {
    let mut target = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    for _ in 0..8 {
        let trimmed = target.trim();
        if let Some(ref_name) = trimmed.strip_prefix("ref:") {
            let ref_name = ref_name.trim();
            let ref_path = git_dir.join(ref_name);
            if let Ok(next) = fs::read_to_string(&ref_path) {
                target = next;
                continue;
            }
            return parse_packed_ref(git_dir, ref_name);
        }
        return hex_to_oid(trimmed);
    }
    None
}

fn config_allows_inproc(git_dir: &Path) -> bool {
    let Ok(cfg) = fs::read_to_string(git_dir.join("config")) else {
        return true;
    };
    let mut section = String::new();
    for line in cfg.lines() {
        let trimmed = line.split('#').next().unwrap_or("").split(';').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().to_ascii_lowercase();
        match (section.as_str(), key.as_str()) {
            ("core", "autocrlf") if val == "true" || val == "input" => return false,
            ("core", "symlinks") if val == "false" => return false,
            ("core", "filemode") if val == "false" => return false,
            ("core", "sparsecheckout") if val == "true" => return false,
            ("core", "bare") if val == "true" => return false,
            ("index", "sparse") if val == "true" => return false,
            ("extensions", "objectformat") if val != "sha1" => return false,
            ("extensions", "worktreeconfig") if val == "true" => return false,
            ("extensions", "relativeworktrees") if val == "true" => return false,
            _ => {}
        }
    }
    true
}

struct ParsedCommit {
    tree_oid: [u8; 20],
    parents: Vec<[u8; 20]>,
    committer_time: i64,
}

fn parse_commit_body(body: &[u8]) -> Option<ParsedCommit> {
    let split = body
        .windows(2)
        .position(|w| w == b"\n\n")
        .unwrap_or(body.len());
    let header_bytes = &body[..split];
    let header_str = std::str::from_utf8(header_bytes).ok()?;
    let mut tree_oid = None;
    let mut parents = Vec::new();
    let mut committer_time = 0i64;
    for line in header_str.lines() {
        if let Some(rest) = line.strip_prefix("tree ") {
            tree_oid = hex_to_oid(rest);
        } else if let Some(rest) = line.strip_prefix("parent ") {
            parents.push(hex_to_oid(rest)?);
        } else if let Some(rest) = line.strip_prefix("committer ")
            && let Some(gt) = rest.rfind('>')
        {
            let tail = rest[gt + 1..].trim();
            if let Some(ts_str) = tail.split_whitespace().next()
                && let Ok(ts) = ts_str.parse::<i64>()
            {
                committer_time = ts;
            }
        }
    }
    Some(ParsedCommit {
        tree_oid: tree_oid?,
        parents,
        committer_time,
    })
}

fn peel_to_commit(store: &GitObjectStore, mut oid: [u8; 20]) -> Option<([u8; 20], ParsedCommit)> {
    for _ in 0..8 {
        let (kind, body) = store.read_object(&oid)?;
        match kind {
            GitObjKind::Commit => return Some((oid, parse_commit_body(&body)?)),
            GitObjKind::Tag => {
                let s = std::str::from_utf8(&body).ok()?;
                let obj_line = s.lines().find_map(|l| l.strip_prefix("object "))?;
                oid = hex_to_oid(obj_line)?;
            }
            _ => return None,
        }
    }
    None
}

fn count_commit_ancestors(
    store: &GitObjectStore,
    head_oid: [u8; 20],
    head_commit: &ParsedCommit,
    shallow_set: &HashSet<[u8; 20]>,
) -> Option<i64> {
    let mut seen: HashSet<[u8; 20]> = HashSet::new();
    let mut q: VecDeque<[u8; 20]> = VecDeque::new();
    seen.insert(head_oid);
    if !shallow_set.contains(&head_oid) {
        for &p in &head_commit.parents {
            if seen.insert(p) {
                q.push_back(p);
            }
        }
    }
    while let Some(cur) = q.pop_front() {
        let (kind, body) = store.read_object(&cur)?;
        if kind != GitObjKind::Commit {
            return None;
        }
        if shallow_set.contains(&cur) {
            continue;
        }
        let parsed = parse_commit_body(&body)?;
        for p in parsed.parents {
            if seen.insert(p) {
                q.push_back(p);
            }
        }
    }
    Some(seen.len() as i64)
}

#[derive(Clone, Debug)]
struct IndexEntry {
    ctime_s: u32,
    ctime_ns: u32,
    mtime_s: u32,
    mtime_ns: u32,
    ino: u32,
    mode: u32,
    size: u32,
    oid: [u8; 20],
    path: Vec<u8>,
}

struct ParsedIndex {
    entries: Vec<IndexEntry>,
    valid_root_tree_oid: Option<[u8; 20]>,
}

fn read_u16_be(b: &[u8], pos: &mut usize) -> Option<u16> {
    let s = b.get(*pos..*pos + 2)?;
    *pos += 2;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn read_u32_be(b: &[u8], pos: &mut usize) -> Option<u32> {
    let s = b.get(*pos..*pos + 4)?;
    *pos += 4;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn decode_git_index_varint(b: &[u8], pos: &mut usize) -> Option<usize> {
    let mut c = *b.get(*pos)?;
    *pos += 1;
    let mut val = (c & 0x7f) as usize;
    while (c & 0x80) != 0 {
        val = val.checked_add(1)?;
        c = *b.get(*pos)?;
        *pos += 1;
        val = (val.checked_shl(7))? | ((c & 0x7f) as usize);
    }
    Some(val)
}

fn parse_tree_ext_root_oid(ext: &[u8]) -> Option<[u8; 20]> {
    let nul = ext.iter().position(|&b| b == 0)?;
    if nul != 0 {
        // First entry is not root ""
        return None;
    }
    let mut pos = nul + 1;
    let sp = ext[pos..].iter().position(|&b| b == b' ')?;
    let entry_count: i64 = std::str::from_utf8(&ext[pos..pos + sp]).ok()?.parse().ok()?;
    pos += sp + 1;
    let nl = ext[pos..].iter().position(|&b| b == b'\n')?;
    pos += nl + 1;
    if entry_count < 0 {
        return None;
    }
    let root_oid: [u8; 20] = ext.get(pos..pos + 20)?.try_into().ok()?;
    pos += 20;
    // Verify no subtree cache-tree node is invalidated under a valid root.
    while pos < ext.len() {
        let sub_nul = ext[pos..].iter().position(|&b| b == 0)?;
        pos += sub_nul + 1;
        let sub_sp = ext[pos..].iter().position(|&b| b == b' ')?;
        let sub_count: i64 = std::str::from_utf8(&ext[pos..pos + sub_sp]).ok()?.parse().ok()?;
        pos += sub_sp + 1;
        let sub_nl = ext[pos..].iter().position(|&b| b == b'\n')?;
        pos += sub_nl + 1;
        if sub_count < 0 {
            return None;
        }
        if pos + 20 > ext.len() {
            return None;
        }
        pos += 20;
    }
    Some(root_oid)
}

fn parse_git_index(bytes: &[u8]) -> Option<ParsedIndex> {
    if bytes.len() < 12 + 20 || &bytes[0..4] != b"DIRC" {
        return None;
    }
    let mut pos = 4usize;
    let version = read_u32_be(bytes, &mut pos)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let n_entries = read_u32_be(bytes, &mut pos)? as usize;
    let end_limit = bytes.len() - 20;

    let mut entries = Vec::with_capacity(n_entries);
    let mut prev_path: Vec<u8> = Vec::new();

    for _ in 0..n_entries {
        let entry_start = pos;
        let ctime_s = read_u32_be(bytes, &mut pos)?;
        let ctime_ns = read_u32_be(bytes, &mut pos)?;
        let mtime_s = read_u32_be(bytes, &mut pos)?;
        let mtime_ns = read_u32_be(bytes, &mut pos)?;
        let _dev = read_u32_be(bytes, &mut pos)?;
        let ino = read_u32_be(bytes, &mut pos)?;
        let mode = read_u32_be(bytes, &mut pos)?;
        let _uid = read_u32_be(bytes, &mut pos)?;
        let _gid = read_u32_be(bytes, &mut pos)?;
        let size = read_u32_be(bytes, &mut pos)?;
        let oid: [u8; 20] = bytes.get(pos..pos + 20)?.try_into().ok()?;
        pos += 20;
        let flags = read_u16_be(bytes, &mut pos)?;

        let stage = (flags >> 12) & 0x3;
        let assume_valid = (flags & 0x8000) != 0;
        if stage != 0 || assume_valid {
            return None;
        }
        if version >= 3 && (flags & 0x4000) != 0 {
            let ext_flags = read_u16_be(bytes, &mut pos)?;
            // Reject CE_SKIP_WORKTREE (0x4000) or CE_INTENT_TO_ADD (0x2000)
            if (ext_flags & 0x6000) != 0 {
                return None;
            }
        }

        let path = if version <= 3 {
            let nul_rel = bytes.get(pos..end_limit)?.iter().position(|&b| b == 0)?;
            let path_slice = &bytes[pos..pos + nul_rel];
            let p = path_slice.to_vec();
            let unpadded = (pos - entry_start) + nul_rel;
            let padded = (unpadded + 8) & !7;
            pos = entry_start + padded;
            p
        } else {
            let strip_len = decode_git_index_varint(bytes, &mut pos)?;
            let keep = prev_path.len().checked_sub(strip_len)?;
            let nul_rel = bytes.get(pos..end_limit)?.iter().position(|&b| b == 0)?;
            let mut p = Vec::with_capacity(keep + nul_rel);
            p.extend_from_slice(&prev_path[..keep]);
            p.extend_from_slice(&bytes[pos..pos + nul_rel]);
            pos += nul_rel + 1;
            prev_path = p.clone();
            p
        };

        entries.push(IndexEntry {
            ctime_s,
            ctime_ns,
            mtime_s,
            mtime_ns,
            ino,
            mode,
            size,
            oid,
            path,
        });
    }

    let mut valid_root_tree_oid = None;
    while pos + 8 <= end_limit {
        let sig: [u8; 4] = bytes[pos..pos + 4].try_into().ok()?;
        pos += 4;
        let ext_len = read_u32_be(bytes, &mut pos)? as usize;
        let ext_end = pos.checked_add(ext_len)?;
        if ext_end > end_limit {
            return None;
        }
        let ext_data = &bytes[pos..ext_end];
        pos = ext_end;

        if &sig == b"sdir" {
            return None;
        }
        if &sig == b"TREE" {
            valid_root_tree_oid = parse_tree_ext_root_oid(ext_data);
        } else if sig[0].is_ascii_lowercase() {
            // Unrecognized mandatory extension
            return None;
        }
    }

    Some(ParsedIndex {
        entries,
        valid_root_tree_oid,
    })
}

fn collect_head_tree_entries(
    store: &GitObjectStore,
    tree_oid: &[u8; 20],
    prefix: &[u8],
    out: &mut Vec<(Vec<u8>, u32, [u8; 20])>,
) -> Option<()> {
    let (kind, body) = store.read_object(tree_oid)?;
    if kind != GitObjKind::Tree {
        return None;
    }
    let mut pos = 0usize;
    while pos < body.len() {
        let sp = body[pos..].iter().position(|&b| b == b' ')?;
        let mode_str = std::str::from_utf8(&body[pos..pos + sp]).ok()?;
        let mode = u32::from_str_radix(mode_str, 8).ok()?;
        pos += sp + 1;
        let nul = body[pos..].iter().position(|&b| b == 0)?;
        let name = &body[pos..pos + nul];
        pos += nul + 1;
        let oid: [u8; 20] = body.get(pos..pos + 20)?.try_into().ok()?;
        pos += 20;

        let mut full = Vec::with_capacity(if prefix.is_empty() {
            name.len()
        } else {
            prefix.len() + 1 + name.len()
        });
        if !prefix.is_empty() {
            full.extend_from_slice(prefix);
            full.push(b'/');
        }
        full.extend_from_slice(name);

        if mode == 0o040000 {
            collect_head_tree_entries(store, &oid, &full, out)?;
        } else {
            out.push((full, mode, oid));
        }
    }
    Some(())
}

fn index_differs_from_head_tree(
    store: &GitObjectStore,
    head_tree_oid: &[u8; 20],
    index: &ParsedIndex,
) -> Option<bool> {
    if let Some(root_oid) = index.valid_root_tree_oid {
        return Some(root_oid != *head_tree_oid);
    }
    let mut head_entries = Vec::with_capacity(index.entries.len());
    collect_head_tree_entries(store, head_tree_oid, b"", &mut head_entries)?;
    if head_entries.len() != index.entries.len() {
        return Some(true);
    }
    head_entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut idx_refs: Vec<(&[u8], u32, &[u8; 20])> = index
        .entries
        .iter()
        .map(|e| (e.path.as_slice(), e.mode, &e.oid))
        .collect();
    idx_refs.sort_by(|a, b| a.0.cmp(b.0));

    for ((hp, hm, hoid), (ip, im, ioid)) in head_entries.iter().zip(idx_refs.iter()) {
        if hp.as_slice() != *ip || *hm != *im || hoid != *ioid {
            return Some(true);
        }
    }
    Some(false)
}

#[derive(Clone, Copy)]
struct IndexCheckOutcome {
    dirty: bool,
    fallback: bool,
}

fn check_single_worktree_entry(
    repo_dir: &Path,
    entry: &IndexEntry,
    idx_mtime_s: u32,
    idx_mtime_ns: u32,
    io_buf: &mut [u8],
) -> (IndexCheckOutcome, InProcTrackedEntry, i64) {
    let rel = Path::new(std::ffi::OsStr::from_bytes(&entry.path));
    let full = repo_dir.join(rel);

    if entry.mode == 0o160000 {
        if full.join(".git").exists() {
            return (
                IndexCheckOutcome {
                    dirty: false,
                    fallback: true,
                },
                InProcTrackedEntry {
                    rel_path: entry.path.clone(),
                    gitlink: true,
                    symlink: false,
                    regular: false,
                    exists: true,
                    executable: false,
                    size: 0,
                    symlink_target: None,
                },
                0,
            );
        }
        let exists = fs::symlink_metadata(&full).is_ok();
        return (
            IndexCheckOutcome {
                dirty: false,
                fallback: false,
            },
            InProcTrackedEntry {
                rel_path: entry.path.clone(),
                gitlink: true,
                symlink: false,
                regular: false,
                exists,
                executable: false,
                size: 0,
                symlink_target: None,
            },
            0,
        );
    }

    let meta = match fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(_) => {
            return (
                IndexCheckOutcome {
                    dirty: true,
                    fallback: false,
                },
                InProcTrackedEntry {
                    rel_path: entry.path.clone(),
                    gitlink: false,
                    symlink: false,
                    regular: false,
                    exists: false,
                    executable: false,
                    size: 0,
                    symlink_target: None,
                },
                0,
            );
        }
    };

    if meta.is_dir() {
        return (
            IndexCheckOutcome {
                dirty: true,
                fallback: false,
            },
            InProcTrackedEntry {
                rel_path: entry.path.clone(),
                gitlink: false,
                symlink: false,
                regular: false,
                exists: false,
                executable: false,
                size: 0,
                symlink_target: None,
            },
            0,
        );
    }

    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let st_mtime_s = meta.mtime() as u32;
    let st_mtime_ns = meta.mtime_nsec() as u32;
    let st_ctime_s = meta.ctime() as u32;
    let st_ctime_ns = meta.ctime_nsec() as u32;
    let st_ino = meta.ino() as u32;

    let racy = st_mtime_s > idx_mtime_s || (st_mtime_s == idx_mtime_s && st_mtime_ns >= idx_mtime_ns);
    let stat_matches = !racy
        && entry.mtime_s == st_mtime_s
        && entry.mtime_ns == st_mtime_ns
        && entry.ctime_s == st_ctime_s
        && entry.ctime_ns == st_ctime_ns
        && entry.ino == st_ino;

    if meta.file_type().is_symlink() {
        if entry.mode != 0o120000 {
            let target = fs::read_link(&full).ok().map(|t| t.as_os_str().as_bytes().to_vec());
            return (
                IndexCheckOutcome {
                    dirty: true,
                    fallback: false,
                },
                InProcTrackedEntry {
                    rel_path: entry.path.clone(),
                    gitlink: false,
                    symlink: true,
                    regular: false,
                    exists: true,
                    executable: false,
                    size: 0,
                    symlink_target: target,
                },
                mtime_secs,
            );
        }
        let Ok(target) = fs::read_link(&full) else {
            return (
                IndexCheckOutcome {
                    dirty: true,
                    fallback: false,
                },
                InProcTrackedEntry {
                    rel_path: entry.path.clone(),
                    gitlink: false,
                    symlink: false,
                    regular: false,
                    exists: false,
                    executable: false,
                    size: 0,
                    symlink_target: None,
                },
                mtime_secs,
            );
        };
        let tbytes = target.as_os_str().as_bytes().to_vec();
        let dirty = if stat_matches && tbytes.len() == entry.size as usize {
            false
        } else {
            sha1_git_object("blob", &tbytes) != entry.oid
        };
        return (
            IndexCheckOutcome {
                dirty,
                fallback: false,
            },
            InProcTrackedEntry {
                rel_path: entry.path.clone(),
                gitlink: false,
                symlink: true,
                regular: false,
                exists: true,
                executable: false,
                size: 0,
                symlink_target: Some(tbytes),
            },
            mtime_secs,
        );
    }

    if meta.is_file() {
        let actual_exec = is_nix_executable(meta.permissions().mode());
        let expected_regular = entry.mode == 0o100644 || entry.mode == 0o100755;
        let expected_exec = entry.mode == 0o100755;
        let actual_size = meta.len();

        let dirty = if !expected_regular || actual_exec != expected_exec || actual_size != entry.size as u64 {
            true
        } else if stat_matches {
            false
        } else {
            match File::open(&full) {
                Ok(f) => sha1_git_reader("blob", actual_size, f, io_buf) != Some(entry.oid),
                Err(_) => true,
            }
        };
        return (
            IndexCheckOutcome {
                dirty,
                fallback: false,
            },
            InProcTrackedEntry {
                rel_path: entry.path.clone(),
                gitlink: false,
                symlink: false,
                regular: true,
                exists: true,
                executable: actual_exec,
                size: actual_size,
                symlink_target: None,
            },
            mtime_secs,
        );
    }

    (
        IndexCheckOutcome {
            dirty: false,
            fallback: true,
        },
        InProcTrackedEntry {
            rel_path: entry.path.clone(),
            gitlink: false,
            symlink: false,
            regular: false,
            exists: false,
            executable: false,
            size: 0,
            symlink_target: None,
        },
        0,
    )
}

pub(crate) fn inspect_local_git_inproc(repo_dir: &Path, shallow: bool) -> Option<InProcGitSnapshot> {
    let git_dir = repo_dir.join(".git");
    if !fs::symlink_metadata(&git_dir)
        .ok()
        .is_some_and(|m| m.is_dir())
    {
        return None;
    }
    if git_dir.join("objects/info/alternates").exists() || git_dir.join("info/grafts").exists() {
        return None;
    }
    if !config_allows_inproc(&git_dir) {
        return None;
    }

    let head_oid = resolve_head_oid(&git_dir)?;
    let store = GitObjectStore::new(&git_dir);
    let (commit_oid, head_commit) = peel_to_commit(&store, head_oid)?;

    let index_path = git_dir.join("index");
    let idx_meta = fs::metadata(&index_path).ok()?;
    let idx_mtime_s = idx_meta.mtime() as u32;
    let idx_mtime_ns = idx_meta.mtime_nsec() as u32;
    let index_bytes = fs::read(&index_path).ok()?;
    let index = parse_git_index(&index_bytes)?;

    let staged_dirty = index_differs_from_head_tree(&store, &head_commit.tree_oid, &index)?;

    let n_entries = index.entries.len();
    let (worktree_dirty, max_dirty_mtime, tracked) = if n_entries >= 64 {
        let n_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8)
            .min(n_entries);
        let next_idx = AtomicUsize::new(0);
        let abort_fallback = AtomicBool::new(false);
        let any_dirty = AtomicBool::new(false);
        let slots: Vec<Mutex<Option<(InProcTrackedEntry, i64)>>> =
            (0..n_entries).map(|_| Mutex::new(None)).collect();

        std::thread::scope(|s| {
            for _ in 0..n_workers {
                let entries = &index.entries;
                let next_idx = &next_idx;
                let abort_fallback = &abort_fallback;
                let any_dirty = &any_dirty;
                let slots = &slots;
                s.spawn(move || {
                    let mut io_buf = vec![0u8; IO_BUF_SIZE];
                    loop {
                        if abort_fallback.load(Ordering::Relaxed) {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(entry) = entries.get(idx) else {
                            break;
                        };
                        let (outcome, tracked_item, mtime) = check_single_worktree_entry(
                            repo_dir,
                            entry,
                            idx_mtime_s,
                            idx_mtime_ns,
                            &mut io_buf,
                        );
                        if outcome.fallback {
                            abort_fallback.store(true, Ordering::Relaxed);
                            return;
                        }
                        if outcome.dirty {
                            any_dirty.store(true, Ordering::Relaxed);
                        }
                        *slots[idx].lock().unwrap() = Some((tracked_item, mtime));
                    }
                });
            }
        });

        if abort_fallback.load(Ordering::Relaxed) {
            return None;
        }
        let mut tracked = Vec::with_capacity(n_entries);
        let mut max_mtime = 0i64;
        for slot in slots {
            let (item, mt) = slot.into_inner().unwrap()?;
            max_mtime = max_mtime.max(mt);
            tracked.push(item);
        }
        (any_dirty.load(Ordering::Relaxed), max_mtime, tracked)
    } else {
        let mut io_buf = vec![0u8; IO_BUF_SIZE];
        let mut any_dirty = false;
        let mut max_mtime = 0i64;
        let mut tracked = Vec::with_capacity(n_entries);
        for entry in &index.entries {
            let (outcome, item, mt) = check_single_worktree_entry(
                repo_dir,
                entry,
                idx_mtime_s,
                idx_mtime_ns,
                &mut io_buf,
            );
            if outcome.fallback {
                return None;
            }
            if outcome.dirty {
                any_dirty = true;
            }
            max_mtime = max_mtime.max(mt);
            tracked.push(item);
        }
        (any_dirty, max_mtime, tracked)
    };

    let dirty = staged_dirty || worktree_dirty;
    let rev_count = if dirty || shallow {
        0
    } else {
        let mut shallow_set = HashSet::new();
        if let Ok(shallow_txt) = fs::read_to_string(git_dir.join("shallow")) {
            for line in shallow_txt.lines() {
                if let Some(oid) = hex_to_oid(line) {
                    shallow_set.insert(oid);
                }
            }
        }
        count_commit_ancestors(&store, commit_oid, &head_commit, &shallow_set)?
    };

    Some(InProcGitSnapshot {
        head_rev: oid_to_hex(&commit_oid),
        tree_oid: oid_to_hex(&head_commit.tree_oid),
        head_commit_time: head_commit.committer_time,
        rev_count,
        dirty,
        max_dirty_mtime,
        entries: tracked,
    })
}
