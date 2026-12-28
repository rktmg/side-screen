//! The phone's waiting sound. It is bounded, and it plays each sample when the
//! picture's clock says so.

use crate::{micros, Packet, VideoClock, CHANNELS, CUSHION, RATE};
use std::collections::VecDeque;

/// No more than this waits, whatever arrives: 400 ms.
pub const MAX_BUFFERED: usize = RATE as usize * 2 / 5;
/// Without a picture to go by, this much is collected before playing.
const START: usize = RATE as usize / 25;
/// Further off than this, a jump is better than creeping.
const JUMP: i64 = 60_000;
/// Closer than this is on time.
const CLOSE: i64 = 10_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Frames thrown away because they were too many or too late.
    pub dropped: u64,
    /// Times that there was nothing to play although something should be.
    pub underruns: u64,
}

#[derive(Debug, Default)]
pub struct Buffer {
    /// Left and right in turn.
    samples: VecDeque<i16>,
    /// Stamp of the first frame waiting.
    head: i64,
    playing: bool,
    pub stats: Stats,
}

impl Buffer {
    pub fn frames(&self) -> usize {
        self.samples.len() / CHANNELS
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.playing = false;
    }

    fn drop_front(&mut self, frames: usize) {
        let frames = frames.min(self.frames());
        self.samples.drain(..frames * CHANNELS);
        self.head += micros(frames);
    }

    pub fn push(&mut self, packet: &Packet) {
        let stamp = packet.timestamp_micros as i64;
        let end = self.head + micros(self.frames());
        // After a gap or a step back, what waits no longer belongs before it.
        if self.samples.is_empty() {
            self.head = stamp;
        } else if (stamp - end).abs() > JUMP {
            self.stats.dropped += self.frames() as u64;
            self.samples.clear();
            self.head = stamp;
        }
        self.samples.extend(&packet.samples);
        if self.frames() > MAX_BUFFERED {
            let over = self.frames() - MAX_BUFFERED;
            self.drop_front(over);
            self.stats.dropped += over as u64;
        }
    }

    /// Fill `out` with what is to be heard at `heard_at`, on the phone's clock.
    /// What is not there is silence.
    pub fn pull(&mut self, out: &mut [i16], clock: &VideoClock, heard_at: u64) {
        out.fill(0);
        let wanted = out.len() / CHANNELS;
        if self.samples.is_empty() {
            if std::mem::take(&mut self.playing) {
                self.stats.underruns += 1;
            }
            return;
        }
        let mut skip = 0;
        // How much too late (positive) or early the first frame is.
        let late = clock.mac_time(heard_at).map(|now| now - CUSHION - self.head);
        let mut correction: isize = 0;
        match late {
            Some(late) if late > JUMP => {
                let frames = (late * i64::from(RATE) / 1_000_000) as usize;
                self.stats.dropped += frames.min(self.frames()) as u64;
                self.drop_front(frames);
            }
            // Silence until it is due.
            Some(late) if late < -JUMP => skip = ((-late) * i64::from(RATE) / 1_000_000) as usize,
            // One frame per call: too little to hear.
            Some(late) if late > CLOSE => correction = 1,
            Some(late) if late < -CLOSE => correction = -1,
            Some(_) => {}
            None if !self.playing && self.frames() < START => return,
            // No picture: only keep the delay from growing.
            None if self.frames() > 4 * START => correction = 1,
            None => {}
        }
        if skip >= wanted || self.samples.is_empty() {
            return;
        }
        self.playing = true;
        if correction > 0 {
            self.drop_front(1);
            self.stats.dropped += 1;
        }
        let repeat = usize::from(correction < 0);
        let take = (wanted - skip - repeat.min(wanted - skip)).min(self.frames());
        let mut at = skip * CHANNELS;
        if repeat == 1 && take > 0 {
            for c in 0..CHANNELS {
                out[at + c] = self.samples[c];
            }
            at += CHANNELS;
        }
        for (to, from) in out[at..].iter_mut().zip(self.samples.drain(..take * CHANNELS)) {
            *to = from;
        }
        self.head += micros(take);
        if take < wanted - skip - repeat.min(wanted - skip) {
            self.stats.underruns += 1;
            self.playing = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PACKET_FRAMES;

    fn packet(stamp: u64, value: i16) -> Packet {
        Packet { timestamp_micros: stamp, samples: vec![value; PACKET_FRAMES * CHANNELS] }
    }

    /// A clock that says: phone time and Mac time are the same.
    fn same() -> VideoClock {
        let mut c = VideoClock::default();
        c.observe(1_000_000, 1_000_000);
        c
    }

    fn pulled(b: &mut Buffer, clock: &VideoClock, at: u64) -> Vec<i16> {
        let mut out = vec![9; PACKET_FRAMES * CHANNELS];
        b.pull(&mut out, clock, at);
        out
    }

    #[test]
    fn sound_is_played_a_cushion_after_the_picture_of_its_time() {
        let (mut b, clock) = (Buffer::default(), same());
        b.push(&packet(1_000_000, 5));
        // Too early: silence, and nothing is lost.
        assert!(pulled(&mut b, &clock, 960_000).iter().all(|&s| s == 0));
        assert_eq!(b.frames(), PACKET_FRAMES);
        assert!(pulled(&mut b, &clock, 1_000_000 + CUSHION as u64).iter().all(|&s| s == 5));
        assert_eq!((b.frames(), b.stats), (0, Stats::default()));
    }

    #[test]
    fn sound_that_is_far_too_old_is_thrown_away() {
        let (mut b, clock) = (Buffer::default(), same());
        for i in 0..30 {
            b.push(&packet(1_000_000 + i * 10_000, i as i16));
        }
        let out = pulled(&mut b, &clock, 1_200_000 + CUSHION as u64);
        assert_eq!(out[0], 20, "the piece of this moment");
        assert_eq!(b.stats.dropped, 20 * PACKET_FRAMES as u64);
    }

    #[test]
    fn it_never_grows_beyond_its_bound() {
        let mut b = Buffer::default();
        for i in 0..10_000 {
            b.push(&packet(i * 10_000, 1));
        }
        assert_eq!(b.frames(), MAX_BUFFERED);
        assert_eq!(b.stats.dropped, (10_000 * PACKET_FRAMES - MAX_BUFFERED) as u64);
    }

    #[test]
    fn running_dry_is_counted_once_and_playing_goes_on_afterwards() {
        let (mut b, clock) = (Buffer::default(), same());
        b.push(&packet(1_000_000, 3));
        let at = 1_000_000 + CUSHION as u64;
        pulled(&mut b, &clock, at);
        for i in 1..5 {
            assert!(pulled(&mut b, &clock, at + i * 10_000).iter().all(|&s| s == 0));
        }
        assert_eq!(b.stats.underruns, 1);
        b.push(&packet(1_200_000, 4));
        assert_eq!(pulled(&mut b, &clock, 1_200_000 + CUSHION as u64)[0], 4);
    }

    #[test]
    fn without_a_picture_it_collects_a_little_and_plays() {
        let (mut b, clock) = (Buffer::default(), VideoClock::default());
        b.push(&packet(0, 2));
        assert!(pulled(&mut b, &clock, 0).iter().all(|&s| s == 0));
        for i in 1..4 {
            b.push(&packet(i * 10_000, 2));
        }
        assert!(pulled(&mut b, &clock, 0).iter().all(|&s| s == 2));
    }

    /// Half an hour in which the phone's sound card is a little fast or slow and
    /// the pieces arrive unevenly, with pictures at changing intervals.
    #[test]
    fn a_long_run_stays_together() {
        for card in [9_990_i64, 10_000, 10_010] {
            let (mut b, mut clock) = (Buffer::default(), VideoClock::default());
            let (mut sent, mut worst, mut seed) = (0u64, 0i64, 1u64);
            for tick in 0..180_000i64 {
                let now = 10_000_000 + tick * card;
                // The Mac's clock is the phone's minus 10 s.
                let mac = now - 10_000_000;
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let delay = 3_000 + (seed >> 40) as i64 % 20_000;
                while sent as i64 * 10_000 + 10_000 + delay <= mac {
                    b.push(&packet(sent * 10_000, 1));
                    sent += 1;
                }
                if tick % (1 + (seed % 9) as i64) == 0 {
                    clock.observe((mac - 5_000).max(0) as u64, now as u64);
                }
                pulled(&mut b, &clock, now as u64);
                if tick > 1000 {
                    // What was just played, against the picture of that time.
                    let played = b.head - 10_000;
                    worst = worst.max((clock.mac_time(now as u64).unwrap() - CUSHION - played).abs());
                }
            }
            assert!(worst < 60_000, "card {card}: apart by {worst} µs");
            assert!(b.frames() <= MAX_BUFFERED);
            assert!(b.stats.underruns < 200, "card {card}: {:?}", b.stats);
        }
    }
}
