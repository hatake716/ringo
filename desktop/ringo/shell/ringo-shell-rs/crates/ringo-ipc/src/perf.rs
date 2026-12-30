//! Zero-dependency mathematical control, memory-bounding, and geometric culling primitives
//! shared by `ringo-comp` (compositor) and `ringo-ui` (desktop shell chrome & widgets):
//!
//! 1. [`FramePacingController`]: Jacobson-style asymmetric EWMA + MAD variance VBlank deadline estimator
//! 2. [`PressureGovernor`] / [`PressureLevel`]: Closed-loop Schmitt-trigger hysteresis controller over PSI & MemAvailable
//! 3. [`BoundedLruCache`]: Exact $O(1)$ dual-bounded `(max_entries, max_bytes)` index-linked LRU cache (zero `unsafe`)
//! 4. [`compute_rounded_opaque_cross`] & [`OcclusionAccumulator`]: Exact Minkowski-inset opaque cross & 2D occlusion culling
//! 5. [`AdaptiveInterval`]: Bounded exponential backoff scaled by [`PressureLevel`]

use std::collections::HashMap;
use std::fs;
use std::hash::Hash;
use std::time::{Duration, Instant};

use crate::protocol::RectI32;

// ---------------------------------------------------------------------------
// 1. Predictive VBlank Deadline Estimator (Jacobson Asymmetric EWMA + MAD)
// ---------------------------------------------------------------------------

const DEFAULT_REFRESH_NS: u64 = 16_666_667; // 60 Hz fallback
const HW_MARGIN_NS: f64 = 600_000.0; // 0.6 ms kernel atomic commit margin
const MIN_LEAD_NS: f64 = 2_000_000.0; // 2.0 ms minimum safe lead time
const MAX_LEAD_FRAC: f64 = 0.85;
const EWMA_ALPHA_UP: f64 = 0.35; // fast upward reaction to spikes
const EWMA_ALPHA_DOWN: f64 = 0.08; // conservative downward decay
const EWMA_BETA_DEV: f64 = 0.25; // MAD smoothing factor
const OVERRUN_WINDOW_FRAMES: u32 = 32;

/// Estimates the latest safe moment to start compositing before the next hardware VBlank
/// so continuous animations and client commits coalesce for lower latency without missing VBlank.
#[derive(Debug, Clone)]
pub struct FramePacingController {
    est_render_ns: f64,
    dev_render_ns: f64,
    refresh_ns: u64,
    last_vblank: Option<Instant>,
    overrun_bits: u32,
    frame_cursor: u32,
    recent_frames: u32,
}

impl Default for FramePacingController {
    fn default() -> Self {
        Self::new(DEFAULT_REFRESH_NS)
    }
}

impl FramePacingController {
    pub fn new(refresh_ns: u64) -> Self {
        let clamped_refresh = refresh_ns.clamp(1_000_000, 100_000_000);
        Self {
            est_render_ns: 2_000_000.0, // 2.0 ms initial prior
            dev_render_ns: 500_000.0,   // 0.5 ms initial MAD prior
            refresh_ns: clamped_refresh,
            last_vblank: None,
            overrun_bits: 0,
            frame_cursor: 0,
            recent_frames: 0,
        }
    }

    /// Updates the expected refresh period (in nanoseconds) when output mode changes.
    pub fn set_refresh_ns(&mut self, refresh_ns: u64) {
        self.refresh_ns = refresh_ns.clamp(1_000_000, 100_000_000);
    }

    pub fn refresh_ns(&self) -> u64 {
        self.refresh_ns
    }

    /// Phase-locks the VBlank epoch to the hardware completion timestamp.
    pub fn record_vblank(&mut self, now: Instant, refresh_ns: u64) {
        self.set_refresh_ns(refresh_ns);
        self.last_vblank = Some(now);
    }

    /// Records a VBlank completion and feeds a high-duration penalty sample when the
    /// submitted frame missed its target VBlank interval due to GPU/driver queueing.
    pub fn record_vblank_completion(
        &mut self,
        now: Instant,
        refresh_ns: u64,
        submitted_at: Option<Instant>,
    ) {
        self.record_vblank(now, refresh_ns);
        if let Some(sub) = submitted_at {
            let period = Duration::from_nanos(self.refresh_ns);
            let miss_threshold = period + period / 2;
            if now.saturating_duration_since(sub) > miss_threshold {
                let penalty_ns = ((self.refresh_ns as f64) * 0.90).round() as u64;
                self.record_render_duration(Duration::from_nanos(penalty_ns));
            }
        }
    }

    /// Updates asymmetric EWMA render time estimate, MAD deviation, and 32-frame overrun window.
    pub fn record_render_duration(&mut self, dur: Duration) {
        let sample_ns = dur.as_nanos() as f64;
        if !sample_ns.is_finite() || sample_ns < 0.0 {
            return;
        }
        let err = sample_ns - self.est_render_ns;
        let alpha = if err > 0.0 {
            EWMA_ALPHA_UP
        } else {
            EWMA_ALPHA_DOWN
        };
        self.est_render_ns += alpha * err;
        self.dev_render_ns += EWMA_BETA_DEV * (err.abs() - self.dev_render_ns);

        let budget_ns = self.refresh_ns as f64 * MAX_LEAD_FRAC;
        let bit_idx = self.frame_cursor % OVERRUN_WINDOW_FRAMES;
        let mask = 1u32 << bit_idx;
        if sample_ns > budget_ns {
            self.overrun_bits |= mask;
        } else {
            self.overrun_bits &= !mask;
        }
        self.frame_cursor = self.frame_cursor.wrapping_add(1);
        if self.recent_frames < OVERRUN_WINDOW_FRAMES {
            self.recent_frames += 1;
        }
    }

    /// Safe lead time before the next VBlank:
    /// `clamp(est + 2.2 * dev + hw_margin, min_lead, 0.85 * refresh)`.
    pub fn lead_time(&self) -> Duration {
        let max_lead = (self.refresh_ns as f64 * MAX_LEAD_FRAC).max(MIN_LEAD_NS);
        let raw = self.est_render_ns + 2.2 * self.dev_render_ns + HW_MARGIN_NS;
        let clamped = raw.clamp(MIN_LEAD_NS, max_lead);
        Duration::from_nanos(clamped.round() as u64)
    }

    /// Returns `None` if a frame should be submitted immediately (idle, missing VBlank anchor,
    /// or inside the safe render lead window), or `Some(deadline)` to coalesce until then.
    pub fn submit_deadline(&self, now: Instant) -> Option<Instant> {
        let last_vb = self.last_vblank?;
        let period = Duration::from_nanos(self.refresh_ns);
        let elapsed = now.saturating_duration_since(last_vb);
        // Idle or stale anchor: never delay the first frame of a new interaction burst.
        if elapsed > period.saturating_mul(2) {
            return None;
        }
        let next_vb = last_vb + period;
        let lead = self.lead_time();
        let deadline = next_vb.checked_sub(lead)?;
        if now >= deadline {
            None
        } else {
            Some(deadline)
        }
    }

    /// Fraction of the last up to 32 frames whose render time exceeded `0.85 * refresh`.
    pub fn overrun_ratio(&self) -> f32 {
        if self.recent_frames == 0 {
            return 0.0;
        }
        (self.overrun_bits.count_ones() as f32 / self.recent_frames as f32).clamp(0.0, 1.0)
    }
}

// ---------------------------------------------------------------------------
// 2. Closed-Loop Schmitt-Trigger Pressure Governor (PSI + MemAvailable + Overruns)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum PressureLevel {
    #[default]
    Normal = 0,
    Elevated = 1,
    Critical = 2,
}

impl PressureLevel {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Elevated,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    /// Polling interval multiplier applied to background timers and telemetry probes.
    #[inline]
    pub fn poll_multiplier(self) -> u32 {
        match self {
            Self::Normal => 1,
            Self::Elevated => 3,
            Self::Critical => 8,
        }
    }

    /// Returns `true` when non-essential background work and speculative caches should be shed.
    #[inline]
    pub fn should_shed_background(self) -> bool {
        self == Self::Critical
    }
}

/// Pure normalized pressure score in `[0.0, 1.0+]` across CPU/memory/IO PSI, free memory, and frame overruns.
pub fn compute_pressure_score(
    cpu_some10: f32,
    mem_some10: f32,
    mem_full10: f32,
    io_full10: f32,
    mem_avail_ratio: f32,
    frame_overrun_ratio: f32,
) -> f32 {
    let cpu = if cpu_some10.is_finite() {
        (cpu_some10 / 60.0).max(0.0)
    } else {
        0.0
    };
    let mem_some = if mem_some10.is_finite() {
        (mem_some10 / 25.0).max(0.0)
    } else {
        0.0
    };
    let mem_full = if mem_full10.is_finite() {
        (mem_full10 / 10.0).max(0.0)
    } else {
        0.0
    };
    let io_full = if io_full10.is_finite() {
        (io_full10 / 30.0).max(0.0)
    } else {
        0.0
    };
    let mem_low = if mem_avail_ratio.is_finite() {
        ((0.20 - mem_avail_ratio) / 0.20).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let overruns = if frame_overrun_ratio.is_finite() {
        frame_overrun_ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    cpu.max(mem_some)
        .max(mem_full)
        .max(io_full)
        .max(mem_low)
        .max(overruns)
}

const PRESSURE_POLL_NORMAL: Duration = Duration::from_secs(2);
const PRESSURE_POLL_STRESSED: Duration = Duration::from_secs(1);
const PRESSURE_MIN_DWELL: Duration = Duration::from_secs(3);
const PRESSURE_EMERGENCY_DWELL: Duration = Duration::from_secs(1);

/// Schmitt-trigger hysteresis governor tracking system resource pressure.
#[derive(Debug, Clone)]
pub struct PressureGovernor {
    level: PressureLevel,
    last_score: f32,
    last_poll_at: Option<Instant>,
    last_transition_at: Option<Instant>,
}

impl Default for PressureGovernor {
    fn default() -> Self {
        Self::new()
    }
}

impl PressureGovernor {
    pub fn new() -> Self {
        Self {
            level: PressureLevel::Normal,
            last_score: 0.0,
            last_poll_at: None,
            last_transition_at: None,
        }
    }

    pub fn level(&self) -> PressureLevel {
        self.level
    }

    pub fn last_score(&self) -> f32 {
        self.last_score
    }

    pub fn poll_multiplier(&self) -> u32 {
        self.level.poll_multiplier()
    }

    pub fn should_shed_background(&self) -> bool {
        self.level.should_shed_background()
    }

    /// Reads Linux PSI + `/proc/meminfo` when rate-limit elapsed and transitions the hysteresis state.
    /// Returns `Some(new_level)` only when the level changed.
    pub fn update(&mut self, frame_overrun_ratio: f32) -> Option<PressureLevel> {
        let now = Instant::now();
        let interval = match self.level {
            PressureLevel::Normal => PRESSURE_POLL_NORMAL,
            PressureLevel::Elevated | PressureLevel::Critical => PRESSURE_POLL_STRESSED,
        };
        if let Some(last) = self.last_poll_at {
            if now.saturating_duration_since(last) < interval {
                return None;
            }
        }
        self.last_poll_at = Some(now);

        let (cpu_some10, _) = read_psi_avg10("/proc/pressure/cpu");
        let (mem_some10, mem_full10) = read_psi_avg10("/proc/pressure/memory");
        let (_, io_full10) = read_psi_avg10("/proc/pressure/io");
        let mem_avail_ratio = read_mem_avail_ratio();
        let score = compute_pressure_score(
            cpu_some10,
            mem_some10,
            mem_full10,
            io_full10,
            mem_avail_ratio,
            frame_overrun_ratio,
        );
        self.update_with_score(score, now)
    }

    /// Advances the Schmitt-trigger state machine using an explicit score and timestamp.
    /// Returns `Some(new_level)` when a transition occurs.
    pub fn update_with_score(&mut self, score: f32, now: Instant) -> Option<PressureLevel> {
        let s = if score.is_finite() { score.max(0.0) } else { 0.0 };
        self.last_score = s;
        let dwell = self
            .last_transition_at
            .map(|t| now.saturating_duration_since(t))
            .unwrap_or(PRESSURE_MIN_DWELL);

        let next = match self.level {
            PressureLevel::Normal => {
                if s >= 0.70 && dwell >= PRESSURE_EMERGENCY_DWELL {
                    PressureLevel::Critical
                } else if s >= 0.35 && dwell >= PRESSURE_MIN_DWELL {
                    PressureLevel::Elevated
                } else {
                    PressureLevel::Normal
                }
            }
            PressureLevel::Elevated => {
                if s >= 0.70 && dwell >= PRESSURE_EMERGENCY_DWELL {
                    PressureLevel::Critical
                } else if s <= 0.20 && dwell >= PRESSURE_MIN_DWELL {
                    PressureLevel::Normal
                } else {
                    PressureLevel::Elevated
                }
            }
            PressureLevel::Critical => {
                if s <= 0.50 && dwell >= PRESSURE_MIN_DWELL {
                    if s <= 0.20 {
                        PressureLevel::Normal
                    } else {
                        PressureLevel::Elevated
                    }
                } else {
                    PressureLevel::Critical
                }
            }
        };

        if next != self.level {
            self.level = next;
            self.last_transition_at = Some(now);
            Some(next)
        } else {
            None
        }
    }
}

fn read_psi_avg10(path: &str) -> (f32, f32) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (0.0, 0.0);
    };
    parse_psi_avg10(&raw)
}

fn parse_psi_avg10(raw: &str) -> (f32, f32) {
    let mut some10 = 0.0_f32;
    let mut full10 = 0.0_f32;
    for line in raw.lines() {
        let target = if line.starts_with("some ") {
            &mut some10
        } else if line.starts_with("full ") {
            &mut full10
        } else {
            continue;
        };
        for tok in line.split_whitespace() {
            if let Some(val) = tok.strip_prefix("avg10=") {
                if let Ok(parsed) = val.parse::<f32>() {
                    *target = parsed;
                }
                break;
            }
        }
    }
    (some10, full10)
}

fn read_mem_avail_ratio() -> f32 {
    let Ok(raw) = fs::read_to_string("/proc/meminfo") else {
        return 1.0;
    };
    let mut total_kib: u64 = 0;
    let mut avail_kib: u64 = 0;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kib = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
        }
        if total_kib > 0 && avail_kib > 0 {
            break;
        }
    }
    if total_kib == 0 {
        return 1.0;
    }
    (avail_kib as f32 / total_kib as f32).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// 3. Exact O(1) Dual-Bounded (entries, bytes) LRU Cache (zero `unsafe`)
// ---------------------------------------------------------------------------

struct LruNode<K, V> {
    key: K,
    value: V,
    weight_bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Index-backed doubly-linked LRU cache strictly bounded by both entry count and byte weight.
pub struct BoundedLruCache<K, V> {
    nodes: Vec<Option<LruNode<K, V>>>,
    free_list: Vec<usize>,
    map: HashMap<K, usize>,
    head: Option<usize>, // most recently used
    tail: Option<usize>, // least recently used
    len: usize,
    bytes_used: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Eq + Hash + Clone, V> BoundedLruCache<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            nodes: Vec::new(),
            free_list: Vec::new(),
            map: HashMap::new(),
            head: None,
            tail: None,
            len: 0,
            bytes_used: 0,
            max_entries,
            max_bytes,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    /// Reads an entry without updating LRU order.
    pub fn peek(&self, key: &K) -> Option<&V> {
        let &idx = self.map.get(key)?;
        self.nodes[idx].as_ref().map(|n| &n.value)
    }

    /// Retrieves an entry and promotes it to the MRU head in $O(1)$.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let idx = *self.map.get(key)?;
        self.move_to_head(idx);
        self.nodes[idx].as_ref().map(|n| &n.value)
    }

    /// Retrieves a mutable entry and promotes it to the MRU head in $O(1)$.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let idx = *self.map.get(key)?;
        self.move_to_head(idx);
        self.nodes[idx].as_mut().map(|n| &mut n.value)
    }

    /// Inserts or replaces an entry, evicting LRU tail entries until within `(max_entries, max_bytes)`.
    pub fn insert(&mut self, key: K, value: V, weight_bytes: usize) {
        if self.max_entries == 0 {
            return;
        }
        if let Some(&idx) = self.map.get(&key) {
            if let Some(node) = self.nodes[idx].as_mut() {
                self.bytes_used = self
                    .bytes_used
                    .saturating_sub(node.weight_bytes)
                    .saturating_add(weight_bytes);
                node.value = value;
                node.weight_bytes = weight_bytes;
            }
            self.move_to_head(idx);
            self.evict_excess(self.max_entries, self.max_bytes);
            return;
        }

        // Make room before inserting so a single oversized entry doesn't transiently blow bounds.
        if self.len >= self.max_entries {
            self.pop_lru();
        }
        let target_bytes = self.max_bytes.saturating_sub(weight_bytes);
        while self.len > 0 && self.bytes_used > target_bytes && self.max_bytes > 0 {
            self.pop_lru();
        }

        let node = LruNode {
            key: key.clone(),
            value,
            weight_bytes,
            prev: None,
            next: self.head,
        };
        let idx = if let Some(free_idx) = self.free_list.pop() {
            self.nodes[free_idx] = Some(node);
            free_idx
        } else {
            let new_idx = self.nodes.len();
            self.nodes.push(Some(node));
            new_idx
        };

        if let Some(old_head) = self.head {
            if let Some(hn) = self.nodes[old_head].as_mut() {
                hn.prev = Some(idx);
            }
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
        self.map.insert(key, idx);
        self.len += 1;
        self.bytes_used = self.bytes_used.saturating_add(weight_bytes);

        self.evict_excess(self.max_entries, self.max_bytes);
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let idx = self.map.remove(key)?;
        self.unlink(idx);
        let node = self.nodes[idx].take()?;
        self.free_list.push(idx);
        self.len -= 1;
        self.bytes_used = self.bytes_used.saturating_sub(node.weight_bytes);
        Some(node.value)
    }

    pub fn clear(&mut self) {
        self.nodes.clear();
        self.free_list.clear();
        self.map.clear();
        self.head = None;
        self.tail = None;
        self.len = 0;
        self.bytes_used = 0;
    }

    /// Evicts least-recently-used entries until `len <= target_entries && bytes_used <= target_bytes`.
    pub fn trim_to(&mut self, target_entries: usize, target_bytes: usize) {
        self.evict_excess(target_entries, target_bytes);
    }

    fn evict_excess(&mut self, max_entries: usize, max_bytes: usize) {
        while self.len > max_entries || (self.len > 0 && max_bytes > 0 && self.bytes_used > max_bytes) {
            if self.pop_lru().is_none() {
                break;
            }
        }
    }

    fn pop_lru(&mut self) -> Option<(K, V)> {
        let idx = self.tail?;
        self.unlink(idx);
        let node = self.nodes[idx].take()?;
        self.map.remove(&node.key);
        self.free_list.push(idx);
        self.len -= 1;
        self.bytes_used = self.bytes_used.saturating_sub(node.weight_bytes);
        Some((node.key, node.value))
    }

    fn unlink(&mut self, idx: usize) {
        let (prev, next) = match self.nodes[idx].as_ref() {
            Some(n) => (n.prev, n.next),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(pn) = self.nodes[p].as_mut() {
                pn.next = next;
            }
        } else {
            self.head = next;
        }
        if let Some(nx) = next {
            if let Some(nn) = self.nodes[nx].as_mut() {
                nn.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        if let Some(n) = self.nodes[idx].as_mut() {
            n.prev = None;
            n.next = None;
        }
    }

    fn move_to_head(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.unlink(idx);
        let old_head = self.head;
        if let Some(n) = self.nodes[idx].as_mut() {
            n.prev = None;
            n.next = old_head;
        }
        if let Some(oh) = old_head {
            if let Some(ohn) = self.nodes[oh].as_mut() {
                ohn.prev = Some(idx);
            }
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }
}

// ---------------------------------------------------------------------------
// 4. Minkowski-Inset Opaque Cross & 2D Occlusion Accumulator
// ---------------------------------------------------------------------------

/// Computes the maximal axis-aligned opaque cross `(vertical_bar, horizontal_bar)` strictly
/// inscribed inside a rounded squircle window of radius `corner_radius` with inset `border_inset`.
/// Every pixel in `V ∪ H` satisfies squircle SDF `d <= -border_inset` for all `n ∈ [2, 4]`,
/// guaranteeing `mask == 1.0` and `border_mask == 0.0`.
pub fn compute_rounded_opaque_cross(
    rect: RectI32,
    corner_radius: f32,
    border_inset: f32,
    ssd_attached: bool,
) -> [Option<RectI32>; 2] {
    if rect.is_empty() {
        return [None, None];
    }
    let m = border_inset.ceil().max(0.0) as i32;
    let c = (corner_radius.max(0.0) + border_inset.max(0.0)).ceil().max(0.0) as i32;
    let m_top = if ssd_attached { 0 } else { m };
    let c_top = if ssd_attached { 0 } else { c };

    let v_w = rect.width.saturating_sub(2 * c);
    let v_h = rect.height.saturating_sub(m_top + m);
    let v_bar = (v_w > 0 && v_h > 0).then(|| RectI32::new(rect.x + c, rect.y + m_top, v_w, v_h));

    let h_w = rect.width.saturating_sub(2 * m);
    let h_h = rect.height.saturating_sub(c_top + c);
    let h_bar = (h_w > 0 && h_h > 0).then(|| RectI32::new(rect.x + m, rect.y + c_top, h_w, h_h));

    [v_bar, h_bar]
}

const MAX_OCCLUSION_RECTS: usize = 8;

/// Bounded front-to-back 2D opaque-region accumulator for $O(1)$ CPU occlusion culling.
#[derive(Debug, Clone, Default)]
pub struct OcclusionAccumulator {
    rects: [RectI32; MAX_OCCLUSION_RECTS],
    count: usize,
}

impl OcclusionAccumulator {
    pub const fn new() -> Self {
        Self {
            rects: [RectI32::new(0, 0, 0, 0); MAX_OCCLUSION_RECTS],
            count: 0,
        }
    }

    pub fn clear(&mut self) {
        self.count = 0;
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Registers a provably opaque rectangle, absorbing contained rects and keeping the largest.
    pub fn add(&mut self, r: RectI32) {
        if r.is_empty() {
            return;
        }
        // Skip if already covered by an existing opaque rect.
        for i in 0..self.count {
            if self.rects[i].contains_rect(r) {
                return;
            }
        }
        // Remove existing rects wholly contained inside `r`.
        let mut i = 0;
        while i < self.count {
            if r.contains_rect(self.rects[i]) {
                self.count -= 1;
                self.rects[i] = self.rects[self.count];
            } else {
                i += 1;
            }
        }
        if self.count < MAX_OCCLUSION_RECTS {
            self.rects[self.count] = r;
            self.count += 1;
        } else {
            // Replace the smallest existing rect if `r` covers more area.
            let mut min_idx = 0;
            let mut min_area = self.rects[0].area();
            for j in 1..self.count {
                let a = self.rects[j].area();
                if a < min_area {
                    min_area = a;
                    min_idx = j;
                }
            }
            if r.area() > min_area {
                self.rects[min_idx] = r;
            }
        }
    }

    /// Returns `true` if `target` is completely covered by either a single opaque rect
    /// or a contiguous horizontal/vertical pair of opaque rects (covers side-by-side and
    /// stacked tiled layouts in $O(1)$).
    pub fn is_occluded(&self, target: RectI32) -> bool {
        if target.is_empty() {
            return true;
        }
        let n = self.count;
        let active = &self.rects[..n];

        // 1. Single-rect containment.
        for &o in active {
            if o.contains_rect(target) {
                return true;
            }
        }
        if n < 2 {
            return false;
        }

        // 2. Pairwise horizontal coverage (e.g., LeftHalf + RightHalf tiled windows).
        for i in 0..n {
            let a = active[i];
            if a.y > target.y || a.y2() < target.y2() || !a.horiz_overlap(target) {
                continue;
            }
            for &b in &active[(i + 1)..n] {
                if b.y > target.y || b.y2() < target.y2() || !b.horiz_overlap(target) {
                    continue;
                }
                let (left, right) = if a.x <= b.x { (a, b) } else { (b, a) };
                if left.x <= target.x && right.x2() >= target.x2() && left.x2() >= right.x {
                    return true;
                }
            }
        }

        // 3. Pairwise vertical coverage (e.g., TopHalf + BottomHalf tiled windows).
        for i in 0..n {
            let a = active[i];
            if a.x > target.x || a.x2() < target.x2() || !a.vert_overlap(target) {
                continue;
            }
            for &b in &active[(i + 1)..n] {
                if b.x > target.x || b.x2() < target.x2() || !b.vert_overlap(target) {
                    continue;
                }
                let (top, bot) = if a.y <= b.y { (a, b) } else { (b, a) };
                if top.y <= target.y && bot.y2() >= target.y2() && top.y2() >= bot.y {
                    return true;
                }
            }
        }

        false
    }
}

// ---------------------------------------------------------------------------
// 5. Adaptive Backoff Interval
// ---------------------------------------------------------------------------

/// Bounded exponential backoff timer scaled by [`PressureLevel`].
#[derive(Debug, Clone, Copy)]
pub struct AdaptiveInterval {
    base_ms: u64,
    max_ms: u64,
    unchanged_streak: u32,
}

impl AdaptiveInterval {
    pub fn new(base_ms: u64, max_ms: u64) -> Self {
        let b = base_ms.max(1);
        Self {
            base_ms: b,
            max_ms: max_ms.max(b),
            unchanged_streak: 0,
        }
    }

    /// Resets immediately to `base_ms` on any change or user interaction.
    pub fn note_change(&mut self) {
        self.unchanged_streak = 0;
    }

    /// Increments the idle/unchanged streak (capped at exponent 4 -> 16x base).
    pub fn note_unchanged(&mut self) {
        self.unchanged_streak = self.unchanged_streak.saturating_add(1).min(4);
    }

    /// Computes the next delay as `clamp(base * 2^(streak.min(4)), base, max) * pressure.poll_multiplier()`.
    pub fn next_delay(&self, pressure: PressureLevel) -> Duration {
        let exp = self.unchanged_streak.min(4);
        let scaled = self
            .base_ms
            .saturating_mul(1u64 << exp)
            .clamp(self.base_ms, self.max_ms);
        Duration::from_millis(scaled.saturating_mul(pressure.poll_multiplier() as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_pacing_ewma_reacts_asymmetric_and_respects_idle() {
        let period_144 = 6_944_444_u64;
        let mut fc = FramePacingController::new(period_144);
        let t0 = Instant::now();

        // Missing VBlank anchor -> submit immediately.
        assert!(fc.submit_deadline(t0).is_none());

        // Phase-lock VBlank and feed a 2ms render duration.
        fc.record_vblank(t0, period_144);
        for _ in 0..8 {
            fc.record_render_duration(Duration::from_micros(2_000));
        }
        let lead_steady = fc.lead_time();
        assert!(
            lead_steady >= Duration::from_micros(2_000)
                && lead_steady <= Duration::from_nanos((period_144 as f64 * MAX_LEAD_FRAC) as u64),
            "unexpected lead_steady={lead_steady:?}"
        );
        // Right after VBlank we can coalesce until deadline.
        let due = fc.submit_deadline(t0 + Duration::from_micros(200));
        assert!(due.is_some());
        // Inside lead window -> submit immediately.
        assert!(fc.submit_deadline(t0 + Duration::from_nanos(period_144) - lead_steady).is_none());
        // Idle (> 2 * period) -> submit immediately.
        assert!(fc.submit_deadline(t0 + Duration::from_nanos(period_144 * 3)).is_none());

        // Single spike increases lead time much faster than steady fast frames decay it.
        fc.record_render_duration(Duration::from_micros(6_500));
        let after_spike = fc.lead_time();
        assert!(after_spike > lead_steady);
        // After a few steady 2ms frames, lead_time decays smoothly back below the spike peak.
        for _ in 0..8 {
            fc.record_render_duration(Duration::from_micros(2_000));
        }
        let after_recover = fc.lead_time();
        assert!(
            after_recover > lead_steady && after_recover < after_spike,
            "lead_steady={lead_steady:?} after_spike={after_spike:?} after_recover={after_recover:?}"
        );
        assert!(fc.overrun_ratio() > 0.0);
    }

    #[test]
    fn frame_pacing_expands_lead_time_on_vblank_miss() {
        let period_144 = 6_944_444_u64;
        let mut fc = FramePacingController::new(period_144);
        let t0 = Instant::now();
        fc.record_vblank(t0, period_144);
        for _ in 0..8 {
            fc.record_render_duration(Duration::from_micros(500));
        }
        let before = fc.lead_time();

        // Simulate a frame submitted at t0 + 1ms whose VBlank did not complete until ~2 periods later.
        let sub = t0 + Duration::from_millis(1);
        let vblank_late = t0 + Duration::from_nanos(period_144 * 2);
        fc.record_vblank_completion(vblank_late, period_144, Some(sub));

        assert!(fc.lead_time() > before, "expected lead_time to expand after missed VBlank");
        assert!(fc.overrun_ratio() > 0.0);
    }

    #[test]
    fn pressure_governor_hysteresis_and_emergency_jump() {
        let mut gov = PressureGovernor::new();
        let t0 = Instant::now();
        assert_eq!(gov.level(), PressureLevel::Normal);

        // Score 0.40 crosses Normal->Elevated threshold (0.35).
        assert_eq!(gov.update_with_score(0.40, t0), Some(PressureLevel::Elevated));
        assert_eq!(gov.poll_multiplier(), 3);

        // Score 0.28 stays Elevated due to hysteresis (must drop <= 0.20).
        assert_eq!(
            gov.update_with_score(0.28, t0 + Duration::from_secs(10)),
            None
        );
        assert_eq!(gov.level(), PressureLevel::Elevated);

        // Score 0.15 before MIN_DWELL (3s) stays Elevated; after 3s recovers to Normal.
        assert_eq!(
            gov.update_with_score(0.15, t0 + Duration::from_secs(1)),
            None
        );
        assert_eq!(
            gov.update_with_score(0.15, t0 + Duration::from_secs(4)),
            Some(PressureLevel::Normal)
        );

        // Emergency jump Normal -> Critical at P >= 0.70 after 1s dwell.
        assert_eq!(
            gov.update_with_score(0.85, t0 + Duration::from_secs(6)),
            Some(PressureLevel::Critical)
        );
        assert!(gov.should_shed_background());
        assert_eq!(gov.poll_multiplier(), 8);

        // Recovering Critical -> Elevated requires P <= 0.50 and MIN_DWELL.
        assert_eq!(
            gov.update_with_score(0.55, t0 + Duration::from_secs(10)),
            None
        );
        assert_eq!(
            gov.update_with_score(0.40, t0 + Duration::from_secs(10)),
            Some(PressureLevel::Elevated)
        );
    }

    #[test]
    fn pressure_parser_and_score_bounds() {
        let sample = "some avg10=15.00 avg60=10.00 avg300=5.00 total=100\nfull avg10=2.50 avg60=1.00 avg300=0.50 total=20\n";
        let (some10, full10) = parse_psi_avg10(sample);
        assert!((some10 - 15.0).abs() < 1e-4);
        assert!((full10 - 2.5).abs() < 1e-4);

        // mem_avail_ratio 0.0 -> 1.0 score.
        assert!((compute_pressure_score(0.0, 0.0, 0.0, 0.0, 0.0, 0.0) - 1.0).abs() < 1e-5);
        // Healthy idle -> 0.0.
        assert_eq!(compute_pressure_score(0.0, 0.0, 0.0, 0.0, 0.75, 0.0), 0.0);
    }

    #[test]
    fn bounded_lru_cache_evicts_by_count_and_bytes_and_updates_recency() {
        let mut cache = BoundedLruCache::new(3, 100);
        cache.insert("a", 1, 30);
        cache.insert("b", 2, 30);
        cache.insert("c", 3, 30);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.bytes_used(), 90);

        // Access "a" so "b" becomes LRU.
        assert_eq!(cache.get(&"a"), Some(&1));
        cache.insert("d", 4, 30);
        assert_eq!(cache.len(), 3);
        assert!(!cache.contains_key(&"b"));
        assert!(cache.contains_key(&"a"));
        assert!(cache.contains_key(&"c"));
        assert!(cache.contains_key(&"d"));

        // Byte-pressure insertion evicts "c" (LRU) and "d" to stay <= 100 bytes.
        cache.insert("e", 5, 65);
        assert!(cache.bytes_used() <= 100);
        assert!(cache.contains_key(&"e"));
        assert!(!cache.contains_key(&"c"));

        // trim_to lowers both bounds cleanly.
        cache.trim_to(1, 70);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.peek(&"e"), Some(&5));

        assert_eq!(cache.remove(&"e"), Some(5));
        assert!(cache.is_empty());
        assert_eq!(cache.bytes_used(), 0);
    }

    #[test]
    fn minkowski_opaque_cross_stays_strictly_inside_squircle() {
        let rect = RectI32::new(100, 50, 800, 600);
        let r = 20.0_f32;
        let inset = 1.75_f32;
        let [v_opt, h_opt] = compute_rounded_opaque_cross(rect, r, inset, false);
        let v = v_opt.expect("vertical bar");
        let h = h_opt.expect("horizontal bar");

        // Verify all 4 corners of both inscribed bars satisfy squircle SDF <= -inset for n in {2, 4}.
        let cx = rect.x as f32 + rect.width as f32 * 0.5;
        let cy = rect.y as f32 + rect.height as f32 * 0.5;
        let hx = rect.width as f32 * 0.5;
        let hy = rect.height as f32 * 0.5;
        for bar in [v, h] {
            for px in [bar.x as f32, bar.x2() as f32] {
                for py in [bar.y as f32, bar.y2() as f32] {
                    let qx = (px - cx).abs() - hx + r;
                    let qy = (py - cy).abs() - hy + r;
                    let ox = qx.max(0.0);
                    let oy = qy.max(0.0);
                    for n in [2.0_f32, 4.0_f32] {
                        let out_d = if ox <= 0.0001 && oy <= 0.0001 {
                            0.0
                        } else {
                            (ox.powf(n) + oy.powf(n)).powf(1.0 / n)
                        };
                        let d = out_d + qx.max(qy).min(0.0) - r;
                        assert!(
                            d <= -inset + 1e-3,
                            "bar corner ({px},{py}) violated SDF at n={n}: d={d} > -{inset}"
                        );
                    }
                }
            }
        }

        // SSD-attached top edge must reach y == rect.y.
        let [v_ssd, h_ssd] = compute_rounded_opaque_cross(rect, r, inset, true);
        assert_eq!(v_ssd.unwrap().y, rect.y);
        assert_eq!(h_ssd.unwrap().y, rect.y);
    }

    #[test]
    fn occlusion_accumulator_handles_single_and_tiled_pairs() {
        let mut occ = OcclusionAccumulator::new();
        let left = RectI32::new(0, 28, 960, 1000);
        let right = RectI32::new(960, 28, 960, 1000);
        occ.add(left);
        assert!(occ.is_occluded(RectI32::new(100, 100, 400, 300)));
        assert!(!occ.is_occluded(RectI32::new(0, 28, 1920, 1000)));

        occ.add(right);
        assert!(occ.is_occluded(RectI32::new(0, 28, 1920, 1000)));
        assert!(occ.is_occluded(RectI32::new(500, 100, 900, 500)));
        assert!(!occ.is_occluded(RectI32::new(0, 0, 1920, 1080)));

        let mut occ_v = OcclusionAccumulator::new();
        occ_v.add(RectI32::new(0, 0, 1920, 540));
        occ_v.add(RectI32::new(0, 540, 1920, 540));
        assert!(occ_v.is_occluded(RectI32::new(0, 0, 1920, 1080)));
    }

    #[test]
    fn adaptive_interval_backoff_and_pressure_scaling() {
        let mut iv = AdaptiveInterval::new(500, 4000);
        assert_eq!(iv.next_delay(PressureLevel::Normal), Duration::from_millis(500));
        iv.note_unchanged();
        assert_eq!(iv.next_delay(PressureLevel::Normal), Duration::from_millis(1000));
        iv.note_unchanged();
        iv.note_unchanged();
        iv.note_unchanged();
        iv.note_unchanged();
        assert_eq!(iv.next_delay(PressureLevel::Normal), Duration::from_millis(4000));
        assert_eq!(iv.next_delay(PressureLevel::Elevated), Duration::from_millis(12000));
        iv.note_change();
        assert_eq!(iv.next_delay(PressureLevel::Critical), Duration::from_millis(4000));
    }
}
