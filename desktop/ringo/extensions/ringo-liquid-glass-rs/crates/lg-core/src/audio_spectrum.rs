//! Pure DSP scaling and temporal smoothing for the media card audio visualizer.

pub const RATE: f64 = 48_000.0;
pub const BANDS: usize = 256;
pub const INTERVAL_MS: u64 = 25;
pub const THRESHOLD_DB: i32 = -90;
pub const BAR_COUNT: usize = 5;

/// Frequency bands (Hz), low to high.
pub const RANGES: [(f64, f64); BAR_COUNT] = [
    (40.0, 150.0),
    (150.0, 400.0),
    (400.0, 1000.0),
    (1000.0, 2500.0),
    (2500.0, 7000.0),
];

const TILT_DB_PER_OCTAVE: f64 = 4.5;
const CEILING_FALL_DB: f64 = 8.0;
const RANGE_DB: f64 = 42.0;
const MIN_CEILING_DB: f64 = -70.0;

pub const BAR_RISE_S: f64 = 0.04;
pub const BAR_FALL_S: f64 = 0.16;

/// Converts raw GStreamer `spectrum` magnitude dB bins into normalized bar levels `[0.0, 1.0]`.
#[derive(Debug, Clone)]
pub struct AudioSpectrumProcessor {
    bands: [(usize, usize); BAR_COUNT],
    tilt: [f64; BAR_COUNT],
    ceiling: f64,
    last_us: Option<i64>,
}

impl Default for AudioSpectrumProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioSpectrumProcessor {
    /// Creates a new spectrum processor with precomputed frequency bands and spectral tilt.
    pub fn new() -> Self {
        let width = (RATE / 2.0) / BANDS as f64;
        let bands = RANGES.map(|(lo, hi)| {
            let first = (lo / width).floor() as usize;
            let end = ((hi / width).ceil() as usize).max(first + 1).min(BANDS);
            (first, end)
        });
        let center0 = (RANGES[0].0 * RANGES[0].1).sqrt();
        let tilt = RANGES.map(|(lo, hi)| {
            let center = (lo * hi).sqrt();
            TILT_DB_PER_OCTAVE * (center / center0).log2()
        });
        Self {
            bands,
            tilt,
            ceiling: MIN_CEILING_DB,
            last_us: None,
        }
    }

    /// Resets the adaptive loudness ceiling when playback or pipeline restarts.
    pub fn reset(&mut self) {
        self.ceiling = MIN_CEILING_DB;
        self.last_us = None;
    }

    /// Converts FFT magnitude bins in dB into `[0.0, 1.0]` bar heights using adaptive ceiling + tilt.
    pub fn process_magnitudes(&mut self, magnitudes: &[f32], now_us: i64) -> [f64; BAR_COUNT] {
        let mut db = [MIN_CEILING_DB; BAR_COUNT];
        for i in 0..BAR_COUNT {
            let (first, end) = self.bands[i];
            if first >= magnitudes.len() {
                continue;
            }
            let hi = end.min(magnitudes.len());
            let count = (hi - first).max(1) as f64;
            let mut power = 0.0f64;
            for &mag in &magnitudes[first..hi] {
                power += 10.0f64.powf(f64::from(mag) / 10.0);
            }
            let avg_db = if power > 0.0 {
                10.0 * (power / count).log10()
            } else {
                THRESHOLD_DB as f64
            };
            db[i] = avg_db + self.tilt[i];
        }

        let dt = match self.last_us {
            Some(prev) if now_us > prev => (now_us - prev) as f64 / 1_000_000.0,
            _ => 0.0,
        };
        self.last_us = Some(now_us);

        let mut next_ceiling = (self.ceiling - CEILING_FALL_DB * dt).max(MIN_CEILING_DB);
        for &v in &db {
            next_ceiling = next_ceiling.max(v);
        }
        self.ceiling = next_ceiling;

        db.map(|v| {
            let norm = ((v - self.ceiling + RANGE_DB) / RANGE_DB).clamp(0.0, 1.0);
            norm.powf(1.5)
        })
    }
}

/// Steps current bar heights exponentially toward `targets` over `dt_s`. Returns `true` if still moving.
pub fn step_bars(levels: &mut [f64; BAR_COUNT], targets: &[f64; BAR_COUNT], dt_s: f64) -> bool {
    let dt = dt_s.max(0.0);
    let mut moving = false;
    for i in 0..BAR_COUNT {
        let target = targets[i];
        let level = levels[i];
        let tau = if target > level {
            BAR_RISE_S
        } else {
            BAR_FALL_S
        };
        let next = target + (level - target) * (-dt / tau).exp();
        if (next - target).abs() < 0.002 {
            levels[i] = target;
        } else {
            levels[i] = next;
            moving = true;
        }
    }
    moving
}

#[cfg(test)]
mod tests {
    use super::{step_bars, AudioSpectrumProcessor, BANDS, BAR_COUNT};

    #[test]
    fn spectrum_stays_bounded_and_responds_to_loudness() {
        let mut proc = AudioSpectrumProcessor::new();
        let quiet = vec![-90.0f32; BANDS];
        let loud = vec![-20.0f32; BANDS];

        let q = proc.process_magnitudes(&quiet, 1_000_000);
        for v in q {
            assert!((0.0..=1.0).contains(&v));
        }
        let l = proc.process_magnitudes(&loud, 1_025_000);
        for v in l {
            assert!(v > 0.2 && v <= 1.0);
        }
        assert!(l[BAR_COUNT - 1] > 0.99);
    }

    #[test]
    fn bar_smoothing_settles_to_target() {
        let mut levels = [0.0; BAR_COUNT];
        let targets = [1.0, 0.5, 0.25, 0.0, 0.8];
        for _ in 0..100 {
            step_bars(&mut levels, &targets, 0.016);
        }
        assert!(!step_bars(&mut levels, &targets, 0.016));
        assert_eq!(levels, targets);
    }
}
