//! 10 バンド BiQuad イコライザー、モノラル合成、デシベル音量スケーリング。

use std::f32::consts::PI;
use std::sync::{Arc, Mutex};

use crate::protocol::{EQ_CENTER_FREQS_HZ, VOLUME_MAX_DB, VOLUME_MIN_DB};

const SAMPLE_RATE_HZ: f32 = 48_000.0;
const FILTER_Q: f32 = 1.4;

#[derive(Clone, Copy, Debug, Default)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    fn peaking(freq_hz: f32, q: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 1e-3 {
            return Self {
                b0: 1.0,
                b1: 0.0,
                b2: 0.0,
                a1: 0.0,
                a2: 0.0,
            };
        }
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE_HZ;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct BiquadState {
    z1: f32,
    z2: f32,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, x: f32, c: &BiquadCoeffs) -> f32 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }
}

#[derive(Clone, Debug)]
pub struct DspParams {
    pub volume_db: f64,
    pub mono: bool,
    pub eq_db: [f64; 10],
}

impl Default for DspParams {
    fn default() -> Self {
        Self {
            volume_db: -20.0,
            mono: false,
            eq_db: [0.0; 10],
        }
    }
}

pub type SharedDspParams = Arc<Mutex<DspParams>>;

pub struct DspProcessor {
    coeffs: [BiquadCoeffs; 10],
    left: [BiquadState; 10],
    right: [BiquadState; 10],
    last_eq: [f64; 10],
    linear_gain: f32,
    mono: bool,
}

impl DspProcessor {
    pub fn new() -> Self {
        let mut proc = Self {
            coeffs: [BiquadCoeffs::default(); 10],
            left: [BiquadState::default(); 10],
            right: [BiquadState::default(); 10],
            last_eq: [f64::NAN; 10],
            linear_gain: 0.1,
            mono: false,
        };
        proc.sync(&DspParams::default());
        proc
    }

    pub fn sync(&mut self, params: &DspParams) {
        let clamped_db = params.volume_db.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB);
        self.linear_gain = 10.0_f32.powf((clamped_db as f32) / 20.0);
        self.mono = params.mono;
        if params.eq_db != self.last_eq {
            for i in 0..10 {
                let db = params.eq_db[i].clamp(-12.0, 12.0) as f32;
                self.coeffs[i] = BiquadCoeffs::peaking(EQ_CENTER_FREQS_HZ[i], FILTER_Q, db);
            }
            self.last_eq = params.eq_db;
        }
    }

    /// 48kHz ステレオ `f32le` インターリーブフレームをインプレース処理する。
    pub fn process_stereo_f32(&mut self, samples: &mut [f32]) {
        for frame in samples.chunks_exact_mut(2) {
            let mut l = frame[0];
            let mut r = frame[1];
            for band in 0..10 {
                let c = &self.coeffs[band];
                if (c.b0 - 1.0).abs() > 1e-6 || c.b1 != 0.0 || c.b2 != 0.0 {
                    l = self.left[band].process(l, c);
                    r = self.right[band].process(r, c);
                }
            }
            if self.mono {
                let mid = (l + r) * 0.5;
                l = mid;
                r = mid;
            }
            frame[0] = (l * self.linear_gain).clamp(-1.0, 1.0);
            frame[1] = (r * self.linear_gain).clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::db_to_percent;

    #[test]
    fn volume_conversion_and_dsp_scaling_behave_as_expected() {
        assert_eq!(db_to_percent(-30.0), 0);
        assert_eq!(db_to_percent(6.0), 100);
        assert_eq!(db_to_percent(-12.0), 50);

        let mut proc = DspProcessor::new();
        proc.sync(&DspParams {
            volume_db: 0.0,
            mono: true,
            eq_db: [0.0; 10],
        });
        let mut buf = [0.8_f32, -0.2_f32, 0.4, 0.4];
        proc.process_stereo_f32(&mut buf);
        assert!((buf[0] - 0.3).abs() < 1e-4);
        assert!((buf[1] - 0.3).abs() < 1e-4);

        proc.sync(&DspParams {
            volume_db: -6.0,
            mono: false,
            eq_db: [6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        });
        let mut tone = [0.5_f32; 256];
        proc.process_stereo_f32(&mut tone);
        assert!(tone.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
    }
}
