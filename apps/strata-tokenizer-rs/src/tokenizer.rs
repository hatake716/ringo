use crate::split::pieces;
use aho_corasick::{AhoCorasick, MatchKind};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};

type Result<T> = std::result::Result<T, String>;

struct Literals {
    matcher: AhoCorasick,
    ids: Vec<u32>,
}

impl Literals {
    fn new(ids: Vec<u32>, tokens: &[Arc<str>]) -> Result<Option<Self>> {
        if ids.is_empty() {
            return Ok(None);
        }
        let matcher = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostLongest)
            .build(ids.iter().map(|id| tokens[*id as usize].as_bytes()))
            .map_err(|e| e.to_string())?;
        Ok(Some(Self { matcher, ids }))
    }
}

#[derive(Default)]
struct PieceCache {
    pieces: HashMap<Box<str>, Box<[u32]>>,
    bytes: usize,
}

pub struct Tokenizer {
    tokens: Vec<Arc<str>>,
    ids: HashMap<Arc<str>, u32>,
    types: Vec<u8>,
    // Adjacent token IDs -> (merge rank, token ID of the concatenation).
    merges: HashMap<(u32, u32), (u32, u32)>,
    ignore_merges: bool,
    byte_ids: [u32; 256],
    unicode_to_byte: [Option<u8>; 512],
    specials: Option<Literals>,
    always: Option<Literals>,
    cache: RwLock<PieceCache>,
}

pub struct Encoding {
    pub ids: Vec<u32>,
    pub marks: Vec<(u32, u32)>,
}

impl Tokenizer {
    pub fn open(dir: &Path) -> Result<Self> {
        let read = |file: &str| fs::read(dir.join(file)).map_err(|e| format!("{file}: {e}"));
        let config: serde_json::Value = serde_json::from_slice(&read("tokenizer.json")?)
            .map_err(|e| format!("tokenizer.json: {e}"))?;
        let pre = config["pre"].as_str();
        if config["model"] != "gpt2" || !matches!(pre, Some("qwen35" | "qwen4")) {
            return Err("native tokenizer requires a qwen35/qwen4 byte-level BPE pack".into());
        }

        let vocab: HashMap<String, u32> =
            serde_json::from_slice(&read("vocab.json")?).map_err(|e| format!("vocab.json: {e}"))?;
        let mut ids = HashMap::with_capacity(vocab.len());
        let mut ordered = vec![None; vocab.len()];
        for (token, id) in vocab {
            let slot = ordered
                .get_mut(id as usize)
                .ok_or("non-contiguous vocabulary")?;
            let token: Arc<str> = token.into();
            if token.is_empty() || slot.replace(token.clone()).is_some() {
                return Err(format!("empty token or duplicate vocabulary id {id}"));
            }
            ids.insert(token, id);
        }
        let tokens: Vec<Arc<str>> = ordered
            .into_iter()
            .collect::<Option<_>>()
            .ok_or("vocabulary has holes")?;
        let types: Vec<u8> = serde_json::from_slice(&read("token_type.json")?)
            .map_err(|e| format!("token_type.json: {e}"))?;
        if types.len() != tokens.len() {
            return Err("vocabulary and token_type lengths differ".into());
        }
        let rules =
            fs::read_to_string(dir.join("merges.txt")).map_err(|e| format!("merges.txt: {e}"))?;
        let mut merges = HashMap::with_capacity(rules.lines().count());
        let mut joined = String::new();
        for (rank, rule) in rules.lines().enumerate() {
            let (a, b) = rule
                .split_once(' ')
                .ok_or_else(|| format!("invalid merge {rank}"))?;
            joined.clear();
            joined.push_str(a);
            joined.push_str(b);
            let find = |s: &str| {
                ids.get(s)
                    .copied()
                    .ok_or_else(|| format!("unknown token in merge {rank}: {s:?}"))
            };
            merges.insert((find(a)?, find(b)?), (rank as u32, find(&joined)?));
        }

        let mut byte_ids = [0; 256];
        let mut unicode_to_byte = [None; 512];
        let mut next = 256;
        for b in 0..=255u8 {
            let code = if matches!(b, 33..=126 | 161..=172 | 174..=255) {
                u32::from(b)
            } else {
                let code = next;
                next += 1;
                code
            };
            let mut utf8 = [0; 4];
            let symbol = char::from_u32(code).unwrap().encode_utf8(&mut utf8);
            byte_ids[b as usize] = *ids
                .get(&*symbol)
                .ok_or_else(|| format!("missing byte token {b}"))?;
            unicode_to_byte[code as usize] = Some(b);
        }

        let special_ids = types
            .iter()
            .enumerate()
            .filter_map(|(i, t)| matches!(t, 3 | 4).then_some(i as u32))
            .collect();
        let always_ids = types
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (*t == 4).then_some(i as u32))
            .collect();
        let specials = Literals::new(special_ids, &tokens)?;
        let always = Literals::new(always_ids, &tokens)?;
        Ok(Self {
            tokens,
            ids,
            types,
            merges,
            ignore_merges: config["ignore_merges"].as_bool() == Some(true) || pre == Some("qwen4"),
            byte_ids,
            unicode_to_byte,
            specials,
            always,
            cache: Default::default(),
        })
    }

    pub fn len(&self) -> usize {
        self.tokens.len()
    }
    pub fn lookup(&self, key: &str) -> Option<u32> {
        self.ids.get(key).copied()
    }
    pub fn token_type(&self, id: u32) -> Option<u8> {
        self.types.get(id as usize).copied()
    }
    pub fn text(&self, id: u32) -> Option<&str> {
        self.tokens.get(id as usize).map(AsRef::as_ref)
    }
    pub fn specials(&self) -> &[u32] {
        self.specials.as_ref().map_or(&[], |s| s.ids.as_slice())
    }

    pub fn append_bytes(&self, id: u32, out: &mut Vec<u8>) -> Result<()> {
        let s = self
            .text(id)
            .ok_or_else(|| format!("token id {id} is outside the vocabulary"))?;
        if matches!(self.types[id as usize], 3 | 4) {
            out.extend_from_slice(s.as_bytes());
        } else {
            for c in s.chars() {
                let byte = self
                    .unicode_to_byte
                    .get(c as usize)
                    .copied()
                    .flatten()
                    .ok_or_else(|| {
                        format!("token {id} contains a character outside the byte alphabet")
                    })?;
                out.push(byte);
            }
        }
        Ok(())
    }

    fn bpe(&self, part: &str) -> Vec<u32> {
        let mut ids: Vec<_> = part.bytes().map(|b| self.byte_ids[b as usize]).collect();
        if self.ignore_merges {
            // Qwen4 takes a vocabulary hit for the whole byte-mapped piece before applying BPE.
            let mut mapped = String::with_capacity(part.len());
            for &id in &ids {
                mapped.push_str(&self.tokens[id as usize]);
            }
            if let Some(id) = self.lookup(&mapped) {
                return vec![id];
            }
        }
        if ids.len() <= 32 {
            while let Some((i, (_, merged))) = ids
                .windows(2)
                .enumerate()
                .filter_map(|(i, w)| self.merges.get(&(w[0], w[1])).map(|rule| (i, rule)))
                .min_by_key(|(_, rule)| rule.0)
            {
                ids[i] = *merged;
                ids.remove(i + 1);
            }
            return ids;
        }
        // A linked list and heap avoid rescanning a long CJK or code piece
        // after each merge. The initial left index breaks ties by position.
        let n = ids.len();
        let mut next: Vec<usize> = (1..=n).collect();
        let mut prev: Vec<usize> = (0..n).map(|i| i.checked_sub(1).unwrap_or(n)).collect();
        let mut heap = BinaryHeap::new();
        let offer = |heap: &mut BinaryHeap<_>, i: usize, j: usize, ids: &[u32]| {
            if let Some(&(rank, merged)) = self.merges.get(&(ids[i], ids[j])) {
                heap.push(Reverse((rank, i, j, ids[i], ids[j], merged)));
            }
        };
        for i in 0..n - 1 {
            offer(&mut heap, i, i + 1, &ids);
        }
        while let Some(Reverse((_, i, j, a, b, merged))) = heap.pop() {
            if ids[i] != a || ids[j] != b || next[i] != j {
                continue;
            }
            ids[i] = merged;
            ids[j] = u32::MAX;
            let k = next[j];
            next[i] = k;
            if k < n {
                prev[k] = i;
                offer(&mut heap, i, k, &ids);
            }
            if prev[i] < n {
                offer(&mut heap, prev[i], i, &ids);
            }
        }
        ids.retain(|&id| id != u32::MAX);
        ids
    }

    fn plain(&self, text: &str, out: &mut Vec<u32>) {
        for piece in pieces(text) {
            if piece.len() == 1 {
                out.push(self.byte_ids[piece.as_bytes()[0] as usize]);
                continue;
            }
            if let Some(ids) = self.cache.read().unwrap().pieces.get(piece) {
                out.extend_from_slice(ids);
                continue;
            }
            let ids = self.bpe(piece);
            out.extend_from_slice(&ids);
            // A resend reuses words, but a single large/unique request should
            // not keep its entire input and output alive for the session.
            if piece.len() <= 8192 {
                let mut cache = self.cache.write().unwrap();
                let size = piece.len() + ids.len() * 4;
                if cache.pieces.len() < 8192
                    && size + cache.bytes <= 4 * 1024 * 1024
                    && !cache.pieces.contains_key(piece)
                {
                    cache.bytes += size;
                    cache.pieces.insert(piece.into(), ids.into_boxed_slice());
                }
            }
        }
    }

    pub fn encode(
        &self,
        text: &str,
        special: bool,
        spans: &[i64],
        marked: bool,
    ) -> Result<Encoding> {
        if text.len() > u32::MAX as usize {
            return Err("text exceeds the native encoder's 32-bit token/mark limit".into());
        }
        let mut encoding = Encoding {
            ids: Vec::new(),
            marks: Vec::new(),
        };
        let mut spans: Vec<_> = spans.chunks_exact(2).map(|v| (v[0], v[1])).collect();
        spans.sort_unstable();
        let mut spans = spans.into_iter().peekable();
        let positions = spans.peek().is_some() || marked;
        let mut masked_until = 0;
        let mut plain_start = 0;
        let mut counted_byte = 0;
        let mut char_pos = 0;
        if let Some(literals) = if special {
            &self.specials
        } else {
            &self.always
        } {
            for m in literals.matcher.find_iter(text) {
                let id = literals.ids[m.pattern().as_usize()];
                if positions {
                    char_pos += text[counted_byte..m.start()].chars().count();
                    counted_byte = m.start();
                    while let Some((_, end)) = spans.next_if(|(start, _)| *start <= char_pos as i64)
                    {
                        masked_until = masked_until.max(end);
                    }
                    if (char_pos as i64) < masked_until {
                        continue;
                    }
                }
                self.plain(&text[plain_start..m.start()], &mut encoding.ids);
                encoding.ids.push(id);
                plain_start = m.end();
                if marked {
                    char_pos += text[m.start()..m.end()].chars().count();
                    counted_byte = m.end();
                    encoding
                        .marks
                        .push((char_pos as u32, encoding.ids.len() as u32));
                }
            }
        }
        self.plain(&text[plain_start..], &mut encoding.ids);
        Ok(encoding)
    }
}
