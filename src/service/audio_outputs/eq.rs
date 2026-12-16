//! Per-speaker three-band equalizer, applied to everything Peckboard sends a
//! speaker (replies, the Test sample, streamed music) after it has been
//! converted to the speaker's rate: a low shelf at 120 Hz (bass), a peak at
//! 1 kHz (mid) and a high shelf at 4 kHz (treble), RBJ "Audio EQ Cookbook"
//! biquads. Boosting lowers the overall level by the largest boost first
//! (headroom), and a soft limiter rounds off what still peaks, so a small
//! speaker distorts less.

use crate::db::models::AudioOutput;

/// Largest boost or cut per band, in dB.
pub const MAX_GAIN_DB: f64 = 12.0;
const BASS_HZ: f64 = 120.0;
const MID_HZ: f64 = 1_000.0;
const MID_Q: f64 = 0.9;
const TREBLE_HZ: f64 = 4_000.0;
/// Above this (of full scale) the limiter starts rounding peaks off.
const LIMIT_KNEE: f32 = 0.9;

/// Band gains in dB.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct EqSettings {
    pub bass_db: f64,
    pub mid_db: f64,
    pub treble_db: f64,
}

impl EqSettings {
    pub fn of(output: &AudioOutput) -> Self {
        Self {
            bass_db: output.eq_bass_db,
            mid_db: output.eq_mid_db,
            treble_db: output.eq_treble_db,
        }
    }

    pub fn is_flat(&self) -> bool {
        self.bass_db == 0.0 && self.mid_db == 0.0 && self.treble_db == 0.0
    }

    /// Every band finite and within ±[`MAX_GAIN_DB`].
    pub fn is_valid(&self) -> bool {
        [self.bass_db, self.mid_db, self.treble_db]
            .iter()
            .all(|g| g.is_finite() && g.abs() <= MAX_GAIN_DB)
    }
}

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    fn new(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn low_shelf(rate: f64, f0: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * f0 / rate;
        let (sin, cos) = w0.sin_cos();
        // Shelf slope S = 1.
        let alpha = sin / 2.0 * 2f64.sqrt();
        let sq = 2.0 * a.sqrt() * alpha;
        Self::new(
            a * ((a + 1.0) - (a - 1.0) * cos + sq),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
            a * ((a + 1.0) - (a - 1.0) * cos - sq),
            (a + 1.0) + (a - 1.0) * cos + sq,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos),
            (a + 1.0) + (a - 1.0) * cos - sq,
        )
    }

    fn high_shelf(rate: f64, f0: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * f0 / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / 2.0 * 2f64.sqrt();
        let sq = 2.0 * a.sqrt() * alpha;
        Self::new(
            a * ((a + 1.0) + (a - 1.0) * cos + sq),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - sq),
            (a + 1.0) - (a - 1.0) * cos + sq,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - sq,
        )
    }

    fn peak(rate: f64, f0: f64, q: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * f0 / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        Self::new(
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        )
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// A running equalizer for one stream of mono s16 audio at one rate. State
/// carries across calls, so chunks of one stream join without clicks.
pub struct Equalizer {
    stages: Vec<Biquad>,
    pre: f64,
}

impl Equalizer {
    /// `None` when `settings` are flat: nothing to do.
    pub fn new(settings: EqSettings, rate: u32) -> Option<Self> {
        if settings.is_flat() || !settings.is_valid() || rate == 0 {
            return None;
        }
        let rate = f64::from(rate);
        let mut stages = Vec::new();
        if settings.bass_db != 0.0 {
            stages.push(Biquad::low_shelf(rate, BASS_HZ, settings.bass_db));
        }
        if settings.mid_db != 0.0 {
            stages.push(Biquad::peak(rate, MID_HZ, MID_Q, settings.mid_db));
        }
        // A shelf at or above Nyquist does nothing useful.
        if settings.treble_db != 0.0 && TREBLE_HZ < rate / 2.0 {
            stages.push(Biquad::high_shelf(rate, TREBLE_HZ, settings.treble_db));
        }
        let boost = settings
            .bass_db
            .max(settings.mid_db)
            .max(settings.treble_db)
            .max(0.0);
        Some(Self {
            stages,
            pre: 10f64.powf(-boost / 20.0),
        })
    }

    /// Equalize little-endian s16 samples in place (a trailing odd byte is
    /// left alone).
    pub fn process(&mut self, pcm: &mut [u8]) {
        for s in pcm.chunks_exact_mut(2) {
            let x = f64::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0 * self.pre;
            let y = self.stages.iter_mut().fold(x, |v, stage| stage.run(v));
            let out = (limit(y as f32) * 32767.0).round() as i16;
            s.copy_from_slice(&out.to_le_bytes());
        }
    }
}

/// Soft limiter: linear below the knee, then rounded smoothly toward full
/// scale instead of clipping.
fn limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= LIMIT_KNEE {
        return x;
    }
    let room = 1.0 - LIMIT_KNEE;
    x.signum() * (LIMIT_KNEE + room * ((a - LIMIT_KNEE) / room).tanh())
}

/// A short music-like sample for hearing the equalizer: a bass line, a
/// chord and a hi-hat over about 3 s, as 16-bit mono WAV at `rate`.
pub fn sample_wav(rate: u32) -> Vec<u8> {
    let rate_f = f64::from(rate);
    let n = (rate_f * 3.2) as usize;
    let bass = [55.0, 55.0, 73.4, 65.4];
    let chord = [220.0, 277.2, 329.6];
    let mut noise: u32 = 0x1234_5678;
    let mut samples = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 / rate_f;
        let beat = (t / 0.4) as usize;
        let in_beat = t - beat as f64 * 0.4;
        let env = (-in_beat * 6.0).exp();
        let b = (2.0 * std::f64::consts::PI * bass[beat % bass.len()] * t).sin() * 0.45 * env;
        let c: f64 = chord
            .iter()
            .map(|f| (2.0 * std::f64::consts::PI * f * t).sin())
            .sum::<f64>()
            * 0.06;
        // Hi-hat: a short burst of noise on every off-beat.
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        let off = ((t + 0.2) / 0.4).fract() * 0.4;
        let hat = if off < 0.03 {
            (f64::from(noise) / f64::from(u32::MAX) - 0.5) * 0.25 * (1.0 - off / 0.03)
        } else {
            0.0
        };
        samples.push((b + c + hat) as f32);
    }
    crate::service::tts::kokoro::encode_wav(&samples, rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, rate: u32, amp: f64) -> Vec<u8> {
        (0..rate as usize)
            .flat_map(|i| {
                let v = (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin()
                    * amp
                    * 32767.0;
                (v as i16).to_le_bytes()
            })
            .collect()
    }

    fn rms(pcm: &[u8]) -> f64 {
        // Skip the first quarter second (filter settling).
        let s: Vec<f64> = pcm
            .chunks_exact(2)
            .map(|b| f64::from(i16::from_le_bytes([b[0], b[1]])))
            .collect();
        let tail = &s[s.len() / 4..];
        (tail.iter().map(|v| v * v).sum::<f64>() / tail.len() as f64).sqrt()
    }

    #[test]
    fn speaker_eq_flat_is_a_no_op() {
        assert!(Equalizer::new(EqSettings::default(), 24_000).is_none());
    }

    #[test]
    fn speaker_eq_bass_boost_lifts_lows_more_than_highs() {
        let settings = EqSettings {
            bass_db: 9.0,
            ..Default::default()
        };
        let gain = |freq: f64| {
            let mut pcm = tone(freq, 24_000, 0.1);
            let before = rms(&pcm);
            Equalizer::new(settings, 24_000).unwrap().process(&mut pcm);
            20.0 * (rms(&pcm) / before).log10()
        };
        // Headroom takes 9 dB off everything; the shelf gives 9 dB back at 60 Hz.
        let low = gain(60.0);
        let high = gain(5_000.0);
        assert!((low - 0.0).abs() < 1.5, "60 Hz gain {low:.1} dB");
        assert!((high + 9.0).abs() < 1.0, "5 kHz gain {high:.1} dB");
    }

    #[test]
    fn speaker_eq_treble_and_mid_hit_their_bands() {
        let gain = |settings: EqSettings, freq: f64| {
            let mut pcm = tone(freq, 24_000, 0.1);
            let before = rms(&pcm);
            Equalizer::new(settings, 24_000).unwrap().process(&mut pcm);
            20.0 * (rms(&pcm) / before).log10()
        };
        let cut_treble = EqSettings {
            treble_db: -6.0,
            ..Default::default()
        };
        assert!((gain(cut_treble, 8_000.0) + 6.0).abs() < 1.0);
        assert!(gain(cut_treble, 100.0).abs() < 0.5);
        let cut_mid = EqSettings {
            mid_db: -6.0,
            ..Default::default()
        };
        assert!((gain(cut_mid, 1_000.0) + 6.0).abs() < 0.5);
        assert!(gain(cut_mid, 60.0).abs() < 0.5);
    }

    #[test]
    fn speaker_eq_boosts_never_clip_hard() {
        let settings = EqSettings {
            bass_db: 12.0,
            mid_db: 12.0,
            treble_db: 12.0,
        };
        let mut pcm = tone(60.0, 24_000, 0.99);
        Equalizer::new(settings, 24_000).unwrap().process(&mut pcm);
        let peak = pcm
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
            .max()
            .unwrap();
        assert!(peak < 32767, "peak {peak}");
    }

    #[test]
    fn speaker_eq_settings_validate_range() {
        assert!(
            EqSettings {
                bass_db: 12.0,
                mid_db: -12.0,
                treble_db: 0.0
            }
            .is_valid()
        );
        assert!(
            !EqSettings {
                bass_db: 12.5,
                ..Default::default()
            }
            .is_valid()
        );
        assert!(
            !EqSettings {
                mid_db: f64::NAN,
                ..Default::default()
            }
            .is_valid()
        );
    }

    #[test]
    fn speaker_eq_sample_is_a_short_wav() {
        let wav = sample_wav(24_000);
        assert_eq!(&wav[..4], b"RIFF");
        let secs = (wav.len() - 44) as f64 / 48_000.0;
        assert!((3.0..3.5).contains(&secs), "{secs}");
    }
}
