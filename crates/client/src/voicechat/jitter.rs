//! Per-speaker jitter buffer (docs/design/M9-voice-chat.md §5): reorders frames by their
//! wrap-aware sequence number, starts a talkspurt after [`PREFETCH`] frames (60 ms) or as soon as
//! its last frame is in, and tells the playout what to do every 20 ms: play a frame, rebuild a
//! lost one from the next packet's FEC, conceal (PLC), or stay idle.

use std::collections::BTreeMap;

/// Frames buffered before a talkspurt starts playing (60 ms).
pub const PREFETCH: usize = 3;
/// More than this many frames (200 ms) queued ahead: skip forward to bound latency.
pub const MAX_QUEUE: u64 = 10;
/// Consecutive missing frames concealed before giving up and re-buffering.
pub const MAX_CONCEAL: u32 = 5;

#[derive(Debug, PartialEq, Eq)]
pub enum Pop {
    /// Decode this packet.
    Frame(Vec<u8>),
    /// The frame is lost but the next packet is here: decode its in-band FEC copy.
    Fec(Vec<u8>),
    /// Lost with nothing after it yet: packet loss concealment.
    Conceal,
    /// Nothing to play (between talkspurts, or buffering).
    Idle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitterStats {
    pub received: u32,
    pub late: u32,
    pub duplicate: u32,
    pub played: u32,
    pub fec: u32,
    pub concealed: u32,
    pub skipped: u32,
    pub talkspurts: u32,
}

#[derive(Default)]
pub struct JitterBuffer {
    /// Extended (unwrapped) sequence -> (packet, end of talkspurt).
    frames: BTreeMap<u64, (Vec<u8>, bool)>,
    last_ext: Option<u64>,
    next: u64,
    playing: bool,
    missing_run: u32,
    pub stats: JitterStats,
}

impl JitterBuffer {
    /// u16 sequence → monotonically increasing u64 (relative to the newest seen).
    fn unwrap(&mut self, seq: u16) -> u64 {
        let ext = match self.last_ext {
            None => (1u64 << 32) + seq as u64,
            Some(last) => {
                let d = seq.wrapping_sub(last as u16) as i16 as i64;
                (last as i64 + d).max(0) as u64
            }
        };
        if self.last_ext.is_none_or(|l| ext > l) {
            self.last_ext = Some(ext);
        }
        ext
    }

    pub fn push(&mut self, seq: u16, end: bool, packet: Vec<u8>) {
        let ext = self.unwrap(seq);
        self.stats.received += 1;
        if self.playing && ext < self.next {
            self.stats.late += 1;
            return;
        }
        if self.frames.contains_key(&ext) {
            self.stats.duplicate += 1;
            return;
        }
        self.frames.insert(ext, (packet, end));
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    #[allow(dead_code)] // tests + stats
    pub fn queued(&self) -> usize {
        self.frames.len()
    }

    /// While playing: the frame due next has arrived.
    pub fn next_ready(&self) -> bool {
        self.frames.contains_key(&self.next)
    }

    /// What to play for the next 20 ms.
    pub fn pop(&mut self) -> Pop {
        if !self.playing {
            let ready = self.frames.len() >= PREFETCH || self.frames.values().any(|(_, end)| *end);
            let Some((&first, _)) = self.frames.first_key_value() else { return Pop::Idle };
            if !ready {
                return Pop::Idle;
            }
            self.playing = true;
            self.next = first;
            self.missing_run = 0;
            self.stats.talkspurts += 1;
        }
        // Drop leftovers older than the playout point.
        while let Some((&k, _)) = self.frames.first_key_value() {
            if k >= self.next {
                break;
            }
            self.frames.pop_first();
            self.stats.late += 1;
        }
        // Too far behind the newest frame: skip ahead (keep PREFETCH frames of slack).
        if let Some((&newest, _)) = self.frames.last_key_value()
            && newest.saturating_sub(self.next) >= MAX_QUEUE
        {
            let to = newest + 1 - PREFETCH as u64;
            self.stats.skipped += (to - self.next) as u32;
            self.next = to;
            while self.frames.first_key_value().is_some_and(|(&k, _)| k < to) {
                self.frames.pop_first();
            }
        }
        if let Some((packet, end)) = self.frames.remove(&self.next) {
            self.next += 1;
            self.missing_run = 0;
            self.stats.played += 1;
            if end {
                self.playing = false;
            }
            return Pop::Frame(packet);
        }
        // The frame at `next` is missing.
        self.missing_run += 1;
        if self.missing_run > MAX_CONCEAL {
            // Talkspurt lost its tail (or the speaker stalled): stop and re-buffer.
            self.playing = false;
            return Pop::Idle;
        }
        let after = self.frames.get(&(self.next + 1)).map(|(p, _)| p.clone());
        self.next += 1;
        match after {
            Some(p) => {
                self.stats.fec += 1;
                Pop::Fec(p)
            }
            None => {
                self.stats.concealed += 1;
                Pop::Conceal
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(i: u16) -> Vec<u8> {
        i.to_le_bytes().to_vec()
    }

    fn frame(p: &Pop) -> Option<u16> {
        match p {
            Pop::Frame(b) => Some(u16::from_le_bytes([b[0], b[1]])),
            _ => None,
        }
    }

    #[test]
    fn waits_for_prefetch_then_plays_in_order() {
        let mut j = JitterBuffer::default();
        j.push(10, false, pkt(10));
        assert_eq!(j.pop(), Pop::Idle);
        j.push(12, false, pkt(12));
        j.push(11, false, pkt(11)); // reordered
        assert_eq!(frame(&j.pop()), Some(10));
        assert_eq!(frame(&j.pop()), Some(11));
        assert_eq!(frame(&j.pop()), Some(12));
        assert_eq!(j.stats.played, 3);
    }

    #[test]
    fn single_lost_frame_uses_fec_burst_uses_plc() {
        let mut j = JitterBuffer::default();
        for s in [0u16, 1, 2, 4, 5] {
            j.push(s, false, pkt(s));
        }
        for want in 0..3 {
            assert_eq!(frame(&j.pop()), Some(want));
        }
        assert_eq!(j.pop(), Pop::Fec(pkt(4))); // frame 3 rebuilt from 4's FEC
        assert_eq!(frame(&j.pop()), Some(4));
        assert_eq!(frame(&j.pop()), Some(5));
        // Nothing more: conceal MAX_CONCEAL frames, then idle.
        for _ in 0..MAX_CONCEAL {
            assert_eq!(j.pop(), Pop::Conceal);
        }
        assert_eq!(j.pop(), Pop::Idle);
        assert!(!j.playing());
        assert_eq!((j.stats.fec, j.stats.concealed), (1, MAX_CONCEAL));
    }

    #[test]
    fn end_flag_closes_talkspurt_and_short_spurts_start_at_once() {
        let mut j = JitterBuffer::default();
        j.push(7, true, pkt(7)); // a one-frame talkspurt
        assert_eq!(frame(&j.pop()), Some(7));
        assert!(!j.playing());
        assert_eq!(j.pop(), Pop::Idle);
        // Next talkspurt after a gap in sequence numbers.
        for s in 20u16..23 {
            j.push(s, false, pkt(s));
        }
        assert_eq!(frame(&j.pop()), Some(20));
        assert_eq!(j.stats.talkspurts, 2);
    }

    #[test]
    fn sequence_wraps() {
        let mut j = JitterBuffer::default();
        for s in [65534u16, 65535, 0, 1] {
            j.push(s, false, pkt(s));
        }
        let got: Vec<_> = (0..4).map(|_| frame(&j.pop())).collect();
        assert_eq!(got, vec![Some(65534), Some(65535), Some(0), Some(1)]);
    }

    #[test]
    fn late_and_duplicate_frames_are_dropped() {
        let mut j = JitterBuffer::default();
        for s in 0u16..4 {
            j.push(s, false, pkt(s));
        }
        j.pop();
        j.pop();
        j.push(0, false, pkt(0)); // already played
        j.push(3, false, pkt(3)); // duplicate
        assert_eq!(j.stats.late, 1);
        assert_eq!(j.stats.duplicate, 1);
        assert_eq!(frame(&j.pop()), Some(2));
    }

    #[test]
    fn overflow_skips_ahead() {
        let mut j = JitterBuffer::default();
        for s in 0u16..30 {
            j.push(s, false, pkt(s));
        }
        let first = frame(&j.pop()).unwrap();
        assert_eq!(first as u64, 30 - PREFETCH as u64);
        assert!(j.stats.skipped >= 20);
    }
}
