//! Optional, not yet wired into a playback pipeline.
//!
//! A jitter buffer for a window's audio: Opus packets arrive over UDP, so
//! they come late, out of order, twice or not at all, and a player needs
//! them once per frame, in order. This puts them back in order by RTP
//! timestamp, holds a little back to absorb the jitter, tells the player
//! where a packet is lost (so it can ask Opus for concealment) and drops
//! what arrived too late to play.
//!
//! It works in frames, not wall-clock time, so it is deterministic and the
//! player stays in charge of timing: it pops one slot per output frame.
//! One buffer is for one stream with a constant packet duration (20 ms,
//! 960 ticks of the 48 kHz RTP clock, as the host sends: `host-core`'s
//! `audio` module); a stream that changes its duration needs a new buffer.
//! It carries any payload `T`, so it is tested without an Opus decoder.

use std::collections::BTreeMap;

/// Ticks of the 48 kHz RTP clock in a 20 ms packet.
pub const TICKS_20_MS: u32 = 960;

/// What the player should play next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot<T> {
    /// The next packet, in order.
    Packet(T),
    /// A packet that never arrived: conceal one frame (for Opus, decode an
    /// empty packet).
    Lost,
}

/// What the buffer has seen, for the stats overlay (tracker#114).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitterStats {
    pub received: u64,
    /// Arrived after its slot had been played or declared lost.
    pub late: u64,
    pub duplicates: u64,
    /// Slots declared lost.
    pub lost: u64,
    /// Packets thrown away because the buffer held too many.
    pub dropped: u64,
    /// Times the buffer ran dry and went back to filling.
    pub underruns: u64,
    /// Times a jump in the timeline (a stream restart) moved it forward.
    pub resyncs: u64,
}

#[derive(Debug)]
pub struct JitterBuffer<T> {
    frame: i64,
    /// Packets held before playing starts, and again after an underrun.
    start_frames: usize,
    /// Packets that must be waiting behind a gap before it counts as lost
    /// rather than late.
    reorder_frames: usize,
    /// The most packets held; more drops the oldest.
    max_frames: usize,
    queue: BTreeMap<i64, T>,
    /// The last raw timestamp seen and its place on the unwrapped line.
    anchor: Option<(u32, i64)>,
    /// Where the next packet should be on the unwrapped line.
    next: i64,
    started: bool,
    /// A packet has been played, so `next` means something.
    played: bool,
    stats: JitterStats,
}

impl<T> JitterBuffer<T> {
    /// A buffer for packets `frame_ticks` apart on the RTP clock, that
    /// starts playing at `start_frames` packets held, calls a gap lost once
    /// `reorder_frames` packets wait behind it, and holds at most
    /// `max_frames`.
    pub fn new(
        frame_ticks: u32,
        start_frames: usize,
        reorder_frames: usize,
        max_frames: usize,
    ) -> Self {
        let max_frames = max_frames.max(1);
        JitterBuffer {
            frame: i64::from(frame_ticks.max(1)),
            start_frames: start_frames.clamp(1, max_frames),
            reorder_frames: reorder_frames.clamp(1, max_frames),
            max_frames,
            queue: BTreeMap::new(),
            anchor: None,
            next: 0,
            started: false,
            played: false,
            stats: JitterStats::default(),
        }
    }

    /// 20 ms packets, 60 ms before playing, a gap lost with 3 behind it,
    /// 160 ms at most: the numbers the Windows player already uses.
    pub fn for_opus() -> Self {
        Self::new(TICKS_20_MS, 3, 3, 8)
    }

    pub fn stats(&self) -> JitterStats {
        self.stats
    }

    /// Packets held now.
    pub fn depth(&self) -> usize {
        self.queue.len()
    }

    /// Takes in a packet with the RTP timestamp it was sent with.
    pub fn push(&mut self, rtp_timestamp: u32, payload: T) {
        self.stats.received += 1;
        let ext = match self.anchor {
            None => 0,
            Some((raw, at)) => at + i64::from(rtp_timestamp.wrapping_sub(raw) as i32),
        };
        self.anchor = Some((rtp_timestamp, ext));
        if self.played && ext < self.next {
            self.stats.late += 1;
            return;
        }
        if self.queue.contains_key(&ext) {
            self.stats.duplicates += 1;
            return;
        }
        self.queue.insert(ext, payload);
        while self.queue.len() > self.max_frames {
            let oldest = *self.queue.keys().next().expect("not empty");
            self.queue.remove(&oldest);
            self.stats.dropped += 1;
            if self.started {
                self.next = *self.queue.keys().next().expect("not empty");
            }
        }
    }

    /// The next slot to play, or `None` when it is not time: still
    /// filling, or waiting for a late packet to show up.
    pub fn pop(&mut self) -> Option<Slot<T>> {
        if !self.started {
            if self.queue.len() < self.start_frames {
                return None;
            }
            self.started = true;
            self.next = *self.queue.keys().next().expect("not empty");
        }
        let Some(&first) = self.queue.keys().next() else {
            self.started = false;
            self.stats.underruns += 1;
            return None;
        };
        if first > self.next + self.frame * self.max_frames as i64 {
            // The timeline jumped (the host restarted the stream): do not
            // play a second of concealment for it.
            self.next = first;
            self.stats.resyncs += 1;
        }
        if first <= self.next + self.frame / 2 {
            let payload = self.queue.remove(&first).expect("first is held");
            self.next = first + self.frame;
            self.played = true;
            return Some(Slot::Packet(payload));
        }
        if self.queue.len() >= self.reorder_frames {
            self.next += self.frame;
            self.played = true;
            self.stats.lost += 1;
            return Some(Slot::Lost);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: u32 = TICKS_20_MS;

    fn buffer() -> JitterBuffer<u32> {
        // Start at 2 held, a gap lost at 2 behind it, 6 at most.
        JitterBuffer::new(F, 2, 2, 6)
    }

    fn take(buffer: &mut JitterBuffer<u32>, n: usize) -> Vec<Slot<u32>> {
        (0..n).map(|_| buffer.pop().expect("a slot")).collect()
    }

    fn drain(buffer: &mut JitterBuffer<u32>) -> Vec<Slot<u32>> {
        std::iter::from_fn(|| buffer.pop()).collect()
    }

    #[test]
    fn waits_to_fill_then_plays_in_order() {
        let mut b = buffer();
        b.push(0, 0);
        assert_eq!(b.pop(), None);
        b.push(F, 1);
        b.push(2 * F, 2);
        assert_eq!(
            drain(&mut b),
            vec![Slot::Packet(0), Slot::Packet(1), Slot::Packet(2)]
        );
        assert_eq!(b.stats().lost, 0);
    }

    #[test]
    fn puts_packets_back_in_order() {
        let mut b = buffer();
        b.push(F, 1);
        b.push(0, 0);
        b.push(3 * F, 3);
        b.push(2 * F, 2);
        assert_eq!(
            drain(&mut b),
            (0..4).map(Slot::Packet).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_gap_is_lost_only_once_enough_wait_behind_it() {
        let mut b = buffer();
        b.push(0, 0);
        b.push(F, 1);
        assert_eq!(take(&mut b, 2), vec![Slot::Packet(0), Slot::Packet(1)]);
        // Packet 2 is missing; 3 alone is not enough to call it lost.
        b.push(3 * F, 3);
        assert_eq!(b.pop(), None);
        b.push(4 * F, 4);
        assert_eq!(
            drain(&mut b),
            vec![Slot::Lost, Slot::Packet(3), Slot::Packet(4)]
        );
        assert_eq!(b.stats().lost, 1);
    }

    #[test]
    fn a_packet_that_shows_up_while_waiting_is_played_not_concealed() {
        let mut b = buffer();
        b.push(0, 0);
        b.push(F, 1);
        take(&mut b, 2);
        b.push(3 * F, 3);
        assert_eq!(b.pop(), None);
        b.push(2 * F, 2);
        assert_eq!(drain(&mut b), vec![Slot::Packet(2), Slot::Packet(3)]);
        assert_eq!(b.stats().lost, 0);
        assert_eq!(b.stats().late, 0);
    }

    #[test]
    fn late_and_duplicate_packets_are_dropped_and_counted() {
        let mut b = buffer();
        b.push(0, 0);
        b.push(F, 1);
        b.push(F, 99);
        b.push(2 * F, 2);
        assert_eq!(b.stats().duplicates, 1);
        take(&mut b, 2);
        // Slot 0 was played: its twin arriving now is late.
        b.push(0, 0);
        assert_eq!(b.stats().late, 1);
        assert_eq!(b.depth(), 1);
    }

    #[test]
    fn a_late_packet_after_its_slot_was_concealed_is_dropped() {
        let mut b = buffer();
        b.push(0, 0);
        b.push(F, 1);
        take(&mut b, 2);
        b.push(3 * F, 3);
        b.push(4 * F, 4);
        assert_eq!(take(&mut b, 1), vec![Slot::Lost]);
        b.push(2 * F, 2);
        assert_eq!(b.stats().late, 1);
        assert_eq!(b.depth(), 2);
    }

    #[test]
    fn the_rtp_clock_wrapping_keeps_the_order() {
        let mut b = buffer();
        let start = u32::MAX - F; // the clock wraps after two packets
        for i in 0..5u32 {
            b.push(start.wrapping_add(i * F), i);
        }
        assert_eq!(
            drain(&mut b),
            (0..5).map(Slot::Packet).collect::<Vec<_>>()
        );
        assert_eq!(b.stats().late, 0);
        assert_eq!(b.stats().lost, 0);
    }

    #[test]
    fn too_many_held_drops_the_oldest() {
        let mut b = buffer();
        for i in 0..9u32 {
            b.push(i * F, i);
        }
        assert_eq!(b.depth(), 6);
        assert_eq!(b.stats().dropped, 3);
        assert_eq!(b.pop(), Some(Slot::Packet(3)));
    }

    #[test]
    fn running_dry_goes_back_to_filling() {
        let mut b = buffer();
        b.push(0, 0);
        b.push(F, 1);
        drain(&mut b);
        assert_eq!(b.stats().underruns, 1);
        // One packet is not enough to start again.
        b.push(2 * F, 2);
        assert_eq!(b.pop(), None);
        b.push(3 * F, 3);
        assert_eq!(drain(&mut b), vec![Slot::Packet(2), Slot::Packet(3)]);
    }

    #[test]
    fn a_jump_in_the_timeline_resyncs_without_a_run_of_concealment() {
        let mut b = buffer();
        b.push(0, 0);
        b.push(F, 1);
        b.push(2 * F, 2);
        take(&mut b, 1);
        // The host restarted the stream far ahead.
        b.push(500 * F, 10);
        b.push(501 * F, 11);
        assert_eq!(
            drain(&mut b),
            vec![
                Slot::Packet(1),
                Slot::Packet(2),
                Slot::Packet(10),
                Slot::Packet(11)
            ]
        );
        assert_eq!(b.stats().resyncs, 1);
        assert_eq!(b.stats().lost, 0);
    }

    #[test]
    fn the_opus_defaults_hold_sixty_milliseconds() {
        let mut b = JitterBuffer::<u32>::for_opus();
        b.push(0, 0);
        b.push(F, 1);
        assert_eq!(b.pop(), None);
        b.push(2 * F, 2);
        assert_eq!(b.pop(), Some(Slot::Packet(0)));
    }
}
