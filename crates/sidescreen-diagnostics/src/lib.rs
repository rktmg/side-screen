//! Real-time diagnostics counters. All fields are atomics — no locking needed.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Diagnostics {
    pub frames_received:  AtomicU64,
    pub frames_encoded:   AtomicU64,
    pub frames_decoded:   AtomicU64,
    pub frames_dropped:   AtomicU64,
    pub bytes_sent:       AtomicU64,
    pub reconnects:       AtomicU64,
    pub latency_sum_us:   AtomicU64,
    pub latency_samples:  AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub frames_received:  u64,
    pub frames_encoded:   u64,
    pub frames_decoded:   u64,
    pub frames_dropped:   u64,
    pub bytes_sent:       u64,
    pub reconnects:       u64,
    pub avg_latency_us:   u64,
}

impl Diagnostics {
    pub fn frame_received(&self)        { self.frames_received.fetch_add(1, Ordering::Relaxed); }
    pub fn frame_encoded(&self)         { self.frames_encoded.fetch_add(1, Ordering::Relaxed); }
    pub fn frame_decoded(&self)         { self.frames_decoded.fetch_add(1, Ordering::Relaxed); }
    pub fn frame_dropped(&self)         { self.frames_dropped.fetch_add(1, Ordering::Relaxed); }
    pub fn bytes_sent(&self, n: u64)    { self.bytes_sent.fetch_add(n, Ordering::Relaxed); }
    pub fn reconnected(&self)           { self.reconnects.fetch_add(1, Ordering::Relaxed); }
    pub fn record_latency_us(&self, us: u64) {
        self.latency_sum_us.fetch_add(us, Ordering::Relaxed);
        self.latency_samples.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        let samples = self.latency_samples.load(Ordering::Relaxed);
        let avg_latency_us = if samples > 0 {
            self.latency_sum_us.load(Ordering::Relaxed) / samples
        } else { 0 };
        Snapshot {
            frames_received:  self.frames_received.load(Ordering::Relaxed),
            frames_encoded:   self.frames_encoded.load(Ordering::Relaxed),
            frames_decoded:   self.frames_decoded.load(Ordering::Relaxed),
            frames_dropped:   self.frames_dropped.load(Ordering::Relaxed),
            bytes_sent:       self.bytes_sent.load(Ordering::Relaxed),
            reconnects:       self.reconnects.load(Ordering::Relaxed),
            avg_latency_us,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counters_increment() {
        let d = Diagnostics::default();
        d.frame_received(); d.frame_encoded(); d.frame_dropped();
        d.bytes_sent(1024); d.reconnected();
        let s = d.snapshot();
        assert_eq!(s.frames_received, 1);
        assert_eq!(s.frames_encoded, 1);
        assert_eq!(s.frames_dropped, 1);
        assert_eq!(s.bytes_sent, 1024);
        assert_eq!(s.reconnects, 1);
    }
    #[test]
    fn latency_average() {
        let d = Diagnostics::default();
        d.record_latency_us(100);
        d.record_latency_us(200);
        assert_eq!(d.snapshot().avg_latency_us, 150);
    }
}
