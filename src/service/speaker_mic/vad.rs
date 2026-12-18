//! Energy voice-activity detection over the speaker's 32 ms mic frames.
//!
//! An adaptive noise floor follows the room while nobody speaks; speech
//! starts when a few frames in a row are well above it, and the phrase ends
//! after a stretch of quiet (or at the length cap). A short pre-roll keeps
//! the word onset the start trigger needed to see.

use std::collections::VecDeque;

/// Samples per hub frame (32 ms at 16 kHz).
#[cfg(test)]
pub(crate) const FRAME_SAMPLES: usize = 512;
/// Frame length in milliseconds.
pub(crate) const FRAME_MS: u32 = 32;

/// Starting noise floor (RMS); the speaker idles at about 60-100 at 12 dB.
const INITIAL_FLOOR: f32 = 80.0;
/// Speech is this many times the noise floor...
const START_FACTOR: f32 = 3.0;
/// ...and never quieter than this.
const MIN_THRESHOLD: f32 = 150.0;
/// Frames in a row above the threshold to call it speech (~100 ms).
const START_FRAMES: u32 = 3;
/// Frames kept from before the start (~320 ms).
const PREROLL_FRAMES: usize = 10;
/// Quiet frames that end a phrase by default (~0.8 s); the speaker's
/// listening settings usually set more ([`Vad::set_end_frames`]).
const END_FRAMES: u32 = 25;
/// Longest phrase (~15 s).
const MAX_FRAMES: usize = 15_000 / FRAME_MS as usize;

/// One finished phrase: its audio and how loud its voiced part was.
#[derive(Debug, Clone)]
pub(crate) struct Phrase {
    pub pcm: Vec<i16>,
    /// Mean RMS of the frames above the speech threshold.
    pub mean_rms: f32,
}

#[derive(Debug)]
pub(crate) enum VadEvent {
    Start,
    End(Phrase),
}

pub(crate) struct Vad {
    floor: f32,
    above: u32,
    below: u32,
    active: bool,
    preroll: VecDeque<Vec<i16>>,
    frames: Vec<Vec<i16>>,
    voiced_rms: f64,
    voiced: u32,
    end_frames: u32,
}

impl Default for Vad {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn rms(frame: &[i16]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let sum: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum / frame.len() as f64).sqrt() as f32
}

impl Vad {
    pub(crate) fn new() -> Self {
        Self {
            floor: INITIAL_FLOOR,
            above: 0,
            below: 0,
            active: false,
            preroll: VecDeque::with_capacity(PREROLL_FRAMES + 1),
            frames: Vec::new(),
            voiced_rms: 0.0,
            voiced: 0,
            end_frames: END_FRAMES,
        }
    }

    /// Quiet frames that end a phrase from now on.
    pub(crate) fn set_end_frames(&mut self, n: u32) {
        self.end_frames = n.max(1);
    }

    /// A phrase is being captured.
    pub(crate) fn active(&self) -> bool {
        self.active
    }

    fn threshold(&self) -> f32 {
        (self.floor * START_FACTOR).max(MIN_THRESHOLD)
    }

    /// Feed one frame; returns a start or a finished phrase.
    pub(crate) fn push(&mut self, frame: Vec<i16>) -> Option<VadEvent> {
        let level = rms(&frame);
        let loud = level > self.threshold();
        if !self.active {
            if loud {
                self.above += 1;
            } else {
                self.above = 0;
                // Fall fast, rise slowly: a door slam shouldn't deafen us.
                let k = if level < self.floor { 0.2 } else { 0.02 };
                self.floor += (level - self.floor) * k;
                self.floor = self.floor.max(1.0);
            }
            self.preroll.push_back(frame);
            if self.preroll.len() > PREROLL_FRAMES {
                self.preroll.pop_front();
            }
            if self.above >= START_FRAMES {
                self.active = true;
                self.below = 0;
                self.frames = self.preroll.drain(..).collect();
                // Only the run of loud frames that started it counts.
                self.voiced_rms = 0.0;
                self.voiced = 0;
                for f in self.frames.iter().rev().take(START_FRAMES as usize) {
                    self.voiced_rms += f64::from(rms(f));
                    self.voiced += 1;
                }
                return Some(VadEvent::Start);
            }
            return None;
        }
        self.frames.push(frame);
        if loud {
            self.below = 0;
            self.voiced_rms += f64::from(level);
            self.voiced += 1;
        } else {
            self.below += 1;
        }
        if self.below >= self.end_frames || self.frames.len() >= MAX_FRAMES {
            return self.flush().map(VadEvent::End);
        }
        None
    }

    /// End the phrase being captured now (the stream paused or dropped).
    pub(crate) fn flush(&mut self) -> Option<Phrase> {
        if !self.active {
            return None;
        }
        self.active = false;
        self.above = 0;
        self.below = 0;
        let pcm = std::mem::take(&mut self.frames).concat();
        let mean_rms = if self.voiced == 0 {
            0.0
        } else {
            (self.voiced_rms / f64::from(self.voiced)) as f32
        };
        self.voiced_rms = 0.0;
        self.voiced = 0;
        Some(Phrase { pcm, mean_rms })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A frame whose RMS is `amp` (a square wave), with a little jitter.
    pub(crate) fn frame(amp: i16) -> Vec<i16> {
        (0..FRAME_SAMPLES)
            .map(|i| if i % 2 == 0 { amp } else { -amp })
            .collect()
    }

    #[test]
    fn speaker_mic_vad_detects_a_phrase_with_preroll_and_mean_rms() {
        let mut vad = Vad::new();
        for _ in 0..40 {
            assert!(vad.push(frame(70)).is_none());
        }
        // Two loud frames are not yet speech.
        assert!(vad.push(frame(1000)).is_none());
        assert!(vad.push(frame(1000)).is_none());
        assert!(matches!(vad.push(frame(1000)), Some(VadEvent::Start)));
        assert!(vad.active());
        for _ in 0..20 {
            assert!(vad.push(frame(1000)).is_none());
        }
        let mut end = None;
        for _ in 0..END_FRAMES {
            if let Some(VadEvent::End(p)) = vad.push(frame(70)) {
                end = Some(p);
            }
        }
        let p = end.expect("phrase ends after the quiet stretch");
        assert!(!vad.active());
        // Pre-roll (10) + 20 voiced + 25 quiet frames.
        assert_eq!(
            p.pcm.len(),
            (PREROLL_FRAMES + 20 + END_FRAMES as usize) * FRAME_SAMPLES
        );
        assert!((p.mean_rms - 1000.0).abs() < 1.0, "{}", p.mean_rms);
    }

    #[test]
    fn speaker_mic_vad_ignores_clicks_and_caps_length() {
        let mut vad = Vad::new();
        // Single loud frames between quiet ones never start speech.
        for _ in 0..20 {
            assert!(vad.push(frame(2000)).is_none());
            assert!(vad.push(frame(60)).is_none());
        }
        // Below the absolute minimum is never speech, however quiet the room.
        let mut vad = Vad::new();
        for _ in 0..50 {
            vad.push(frame(10));
        }
        for _ in 0..10 {
            assert!(vad.push(frame(140)).is_none());
        }
        // Endless speech ends at the cap.
        let mut vad = Vad::new();
        let mut ended = false;
        for _ in 0..MAX_FRAMES + 5 {
            if let Some(VadEvent::End(p)) = vad.push(frame(1500)) {
                assert!(p.pcm.len() <= MAX_FRAMES * FRAME_SAMPLES);
                ended = true;
                break;
            }
        }
        assert!(ended);
    }
}
