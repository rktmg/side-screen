//! The one clock of picture and sound.

use crate::micros;

/// How much later than the picture the sound is played, so that a piece that
/// is a little late on the cable is not missed. Too little to be noticed.
pub const CUSHION: i64 = 50_000;

/// On the Mac: the time of each piece of sound. Counting samples gives stamps
/// without jitter; the clock of the picture is followed if the two part, for
/// example after a pause in the sound or a change of the audio device.
#[derive(Debug, Default)]
pub struct Stamper {
    next: Option<i64>,
}

/// Further apart than this, counting starts anew from the clock.
const RESYNC: i64 = 40_000;

impl Stamper {
    /// `now`: when these `frames` had just been heard.
    pub fn stamp(&mut self, now: u64, frames: usize) -> u64 {
        let began = now as i64 - micros(frames);
        let at = match self.next {
            Some(next) if (next - began).abs() <= RESYNC => {
                // Creep towards the clock, so that the sound card's own pace
                // does not add up.
                next + (began - next) / 64
            }
            _ => began,
        };
        self.next = Some(at + micros(frames));
        at.max(0) as u64
    }
}

/// On the phone: how far its own clock is from the Mac's, measured at the
/// moment pictures are shown.
#[derive(Debug, Default)]
pub struct VideoClock {
    /// Phone time minus Mac time.
    offset: Option<i64>,
}

/// A step this large is a new stream, not a late picture.
const NEW_CLOCK: i64 = 1_000_000;

impl VideoClock {
    /// The picture stamped `stamp` by the Mac is on the screen at `now`.
    pub fn observe(&mut self, stamp: u64, now: u64) {
        let new = now as i64 - stamp as i64;
        self.offset = Some(match self.offset {
            // Late pictures are common, early ones impossible: follow an
            // earlier one quickly and a later one slowly.
            Some(old) if (new - old).abs() < NEW_CLOCK => old + (new - old) / if new < old { 4 } else { 32 },
            _ => new,
        });
    }

    /// The Mac's time of the picture that is on the screen now.
    pub fn mac_time(&self, now: u64) -> Option<i64> {
        self.offset.map(|o| now as i64 - o)
    }

    pub fn reset(&mut self) {
        self.offset = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_follow_the_samples_through_jitter_and_the_clock_through_gaps() {
        let mut s = Stamper::default();
        let first = s.stamp(1_000_000, 480);
        assert_eq!(first, 990_000);
        // Delivered 8 ms late: the sound was still continuous.
        let second = s.stamp(1_018_000, 480);
        assert!((1_000_000..1_000_200).contains(&second), "{second}");
        // Silence for two seconds.
        assert_eq!(s.stamp(3_000_000, 480), 2_990_000);
    }

    #[test]
    fn a_sound_card_that_runs_fast_does_not_drift_away() {
        let mut s = Stamper::default();
        // Its "10 ms" pass in 9.99 ms of the clock, for half an hour.
        let worst = (1..180_000u64)
            .map(|i| {
                let now = 5_000_000 + i * 9_990;
                (s.stamp(now, 480) as i64 - (now as i64 - 10_000)).abs()
            })
            .max()
            .unwrap();
        assert!(worst < 2_000, "{worst}");
    }

    #[test]
    fn the_phone_learns_the_offset_and_shrugs_off_late_pictures() {
        let mut c = VideoClock::default();
        assert_eq!(c.mac_time(5), None);
        c.observe(100_000, 5_100_000);
        assert_eq!(c.mac_time(6_000_000), Some(1_000_000));
        c.observe(200_000, 5_500_000); // one picture 300 ms late
        assert!(c.mac_time(6_000_000).unwrap() > 1_000_000 - 10_000);
        // A new stream starts its clock at zero again.
        c.observe(0, 60_000_000);
        assert_eq!(c.mac_time(60_000_000), Some(0));
        c.reset();
        assert_eq!(c.mac_time(1), None);
    }
}
