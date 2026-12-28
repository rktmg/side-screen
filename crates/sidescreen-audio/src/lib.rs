//! The sound: its one format, the clock it shares with the picture, and the
//! phone's buffer that keeps the two together. Nothing here touches hardware,
//! so all of it is tested on any machine.
//!
//! The Mac stamps picture and sound with one clock. The phone notes when a
//! picture with a given stamp is on its screen, which tells how far that clock
//! is from its own, and plays the sound of the same stamp [`CUSHION`] later.

#![forbid(unsafe_code)]

mod buffer;
mod clock;

pub use buffer::{Buffer, Stats, MAX_BUFFERED};
pub use clock::{Stamper, VideoClock, CUSHION};

/// Samples per second, always.
pub const RATE: u32 = 48_000;
/// Left and right, always.
pub const CHANNELS: usize = 2;
/// The longest piece that is sent: a tenth of a second.
pub const MAX_FRAMES: usize = RATE as usize / 10;
/// How long a piece usually is.
pub const PACKET_FRAMES: usize = RATE as usize / 100;

/// How long `frames` take to play, in microseconds.
pub fn micros(frames: usize) -> i64 {
    frames as i64 * 1_000_000 / i64::from(RATE)
}

/// A piece of sound: `samples` holds left and right in turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// When the first sample was heard on the Mac, on the picture's clock.
    pub timestamp_micros: u64,
    pub samples: Vec<i16>,
}

impl Packet {
    pub fn frames(&self) -> usize {
        self.samples.len() / CHANNELS
    }

    /// Time stamp, then the samples, little endian.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + 2 * self.samples.len());
        out.extend_from_slice(&self.timestamp_micros.to_be_bytes());
        out.extend(self.samples.iter().flat_map(|s| s.to_le_bytes()));
        out
    }

    /// `None` for anything that is not a whole number of frames of a sensible
    /// length.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        let (stamp, data) = payload.split_at_checked(8)?;
        if data.is_empty() || data.len() % (2 * CHANNELS) != 0 || data.len() > MAX_FRAMES * 2 * CHANNELS {
            return None;
        }
        Some(Self {
            timestamp_micros: u64::from_be_bytes(stamp.try_into().ok()?),
            samples: data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect(),
        })
    }
}

/// The channels of a block of sound as macOS describes it: either one buffer
/// per channel, or buffers that hold `n` channels in turn.
pub fn channels_of(buffers: &[(usize, &[f32])]) -> Vec<Vec<f32>> {
    let mut out = Vec::new();
    for &(n, samples) in buffers {
        for c in 0..n.min(samples.len()) {
            out.push(samples.iter().skip(c).step_by(n).copied().collect());
        }
    }
    out
}

/// From the floating point samples that macOS delivers, one slice per channel,
/// at any rate, to the one format. Keeps its place between calls.
#[derive(Debug, Default)]
pub struct Converter {
    rate: u32,
    /// Where the next output sample lies, in input frames, from the frame kept.
    position: f64,
    last: Option<[f32; 2]>,
}

impl Converter {
    /// `channels` has one slice per channel, all of the same length. One
    /// channel is heard on both sides; beyond two are left out.
    pub fn convert(&mut self, rate: u32, channels: &[&[f32]]) -> Vec<i16> {
        let Some(&left) = channels.first() else { return Vec::new() };
        let right = channels.get(1).copied().unwrap_or(left);
        let frames = left.len().min(right.len());
        if rate == 0 || frames == 0 {
            return Vec::new();
        }
        if rate != self.rate {
            (self.rate, self.position, self.last) = (rate, 0.0, None);
        }
        let step = f64::from(rate) / f64::from(RATE);
        let held = usize::from(self.last.is_some());
        let at = |i: usize| match self.last {
            Some(l) if i == 0 => l,
            _ => [finite(left[i - held]), finite(right[i - held])],
        };
        let total = frames + held;
        let mut out = Vec::with_capacity((total as f64 / step) as usize * CHANNELS + CHANNELS);
        while self.position + 1.0 < total as f64 {
            let i = self.position as usize;
            let part = (self.position - i as f64) as f32;
            let (a, b) = (at(i), at(i + 1));
            for c in 0..CHANNELS {
                out.push(to_i16(a[c] + (b[c] - a[c]) * part));
            }
            self.position += step;
        }
        self.position -= (total - 1) as f64;
        self.last = Some([finite(left[frames - 1]), finite(right[frames - 1])]);
        out
    }
}

/// Anything that is not a number is silence; it would spoil its neighbors.
fn finite(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

fn to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// The phone's own volume on top of the system's: `percent` of 100.
pub fn set_volume(samples: &mut [i16], percent: u8, muted: bool) {
    let percent = if muted { 0 } else { i32::from(percent.min(100)) };
    if percent < 100 {
        // Squared, so that the middle of the slider sounds like the middle.
        let gain = percent * percent;
        for s in samples {
            *s = (i32::from(*s) * gain / 10_000) as i16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_survives_the_cable_and_nonsense_does_not() {
        let p = Packet { timestamp_micros: 7_000_001, samples: vec![0, -1, i16::MAX, i16::MIN] };
        assert_eq!(Packet::decode(&p.encode()), Some(p.clone()));
        assert_eq!(p.frames(), 2);
        for bad in [0, 7, 8, 9, 11, 13] {
            assert_eq!(Packet::decode(&vec![0; bad]), None, "{bad} bytes");
        }
        assert!(Packet::decode(&vec![0; 8 + MAX_FRAMES * 4]).is_some());
        assert_eq!(Packet::decode(&vec![0; 8 + MAX_FRAMES * 4 + 4]), None);
    }

    #[test]
    fn stereo_at_the_same_rate_is_passed_on_sample_for_sample() {
        let (l, r) = ([0.0, 0.5, -0.5, 1.0, 2.0], [1.0, -1.0, f32::NAN, 0.25, -9.0]);
        let mut c = Converter::default();
        let mut out = c.convert(RATE, &[&l, &r]);
        out.extend(c.convert(RATE, &[&[0.0], &[0.0]]));
        assert_eq!(out, [0, 32767, 16383, -32767, -16383, 0, 32767, 8191, 32767, -32767]);
    }

    #[test]
    fn another_rate_is_converted_without_gaining_or_losing_time() {
        for rate in [8_000, 22_050, 44_100, 48_000, 96_000, 192_000] {
            let mut c = Converter::default();
            let block = vec![0.25; rate as usize / 100];
            let frames: usize = (0..1000).map(|_| c.convert(rate, &[&block]).len() / CHANNELS).sum();
            // As long out as in, to within a few samples.
            let expected = 1000 * block.len() * RATE as usize / rate as usize;
            assert!(frames.abs_diff(expected) <= 8, "{rate} Hz gave {frames}, not {expected}");
        }
        assert!(Converter::default().convert(0, &[&[1.0]]).is_empty());
        assert!(Converter::default().convert(RATE, &[]).is_empty());
    }

    #[test]
    fn planar_and_interleaved_blocks_give_the_same_channels() {
        let expected = vec![vec![1.0, 2.0], vec![3.0, 4.0]];
        assert_eq!(channels_of(&[(1, &[1.0, 2.0]), (1, &[3.0, 4.0])]), expected);
        assert_eq!(channels_of(&[(2, &[1.0, 3.0, 2.0, 4.0])]), expected);
        assert!(channels_of(&[(0, &[1.0]), (1, &[])]).is_empty());
    }

    #[test]
    fn volume_and_mute() {
        let sample = [1000, -1000, i16::MIN];
        let at = |percent, muted| {
            let mut s = sample;
            set_volume(&mut s, percent, muted);
            s
        };
        assert_eq!(at(100, false), sample);
        assert_eq!(at(200, false), sample);
        assert_eq!(at(50, false), [250, -250, -8192]);
        assert_eq!(at(0, false), [0; 3]);
        assert_eq!(at(100, true), [0; 3]);
    }
}
