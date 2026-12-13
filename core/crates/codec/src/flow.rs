use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub(crate) const MIN_BITRATE: u32 = 300_000;
pub(crate) const MAX_BITRATE: u32 = 8_000_000;
pub(crate) const MIN_FPS: u32 = 5;
pub(crate) const MAX_FPS: u32 = 30;

/// One instance per session. Bitrates are in bits per second.
#[derive(Debug, Clone)]
pub struct RateControl {
    bitrate: u32,
    fps: u32,
    clean_seconds: u8,
}

impl Default for RateControl {
    fn default() -> Self {
        Self {
            bitrate: 2_000_000,
            fps: MAX_FPS,
            clean_seconds: 0,
        }
    }
}

impl RateControl {
    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }
    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// Call before encoding. Exclude data already sent but awaiting ACK.
    pub fn backlogged(&self, bytes: usize) -> bool {
        bytes > (self.bitrate / 40) as usize // 0.2s, eight bits per byte
    }

    pub fn deadline(&self, bytes: usize, keyframe: bool) -> Duration {
        let floor = Duration::from_secs(1);
        if keyframe {
            floor.max(Duration::from_secs_f64(
                bytes as f64 * 24.0 / self.bitrate as f64,
            ))
        } else {
            floor
        }
    }

    /// Count only drops caused by backpressure, once per second.
    pub fn update(&mut self, dropped: u32, expected: u32) {
        if dropped > 0 {
            self.clean_seconds = 0;
            if self.bitrate == MIN_BITRATE {
                self.fps = (self.fps - 5).max(MIN_FPS);
            } else if dropped > expected / 5 {
                self.bitrate = (self.bitrate * 7 / 10).max(MIN_BITRATE);
            }
        } else {
            self.clean_seconds += 1;
            if self.clean_seconds == 5 {
                self.clean_seconds = 0;
                self.bitrate = (self.bitrate * 11 / 10).min(MAX_BITRATE);
                self.fps = (self.fps + 5).min(MAX_FPS);
            }
        }
    }
}

/// Coalesce forced captures. Pending requests must also wake an idle desktop.
#[derive(Debug)]
pub struct Keyframes {
    last: Option<Instant>,
    pending: bool,
}

impl Default for Keyframes {
    fn default() -> Self {
        Self {
            last: None,
            pending: true,
        }
    }
}

impl Keyframes {
    pub fn request(&mut self) {
        self.pending = true;
    }
    pub fn pending(&self) -> bool {
        self.pending
    }
    pub fn take(&mut self, now: Instant) -> bool {
        if self.pending
            && self
                .last
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
        {
            self.last = Some(now);
            self.pending = false;
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
pub struct Batch<T> {
    pub ready: Vec<T>,
    pub request_keyframe: bool,
}

const WAIT: Duration = Duration::from_millis(100);
// At most three ordinary frames in one 100 ms window, plus allowance for
// bursts. Bound memory even when an invalid sender ignores the FPS limit.
const MAX_PENDING: usize = 8;

/// Reorder completed streams for a single desktop epoch. The caller must
/// poll while idle. A reset with a known sequence number marks a gap.
pub struct Reorder<T> {
    next: u64,
    waiting_for_key: bool,
    queued: BTreeMap<u64, (Instant, Option<T>)>,
}

impl<T> Reorder<T> {
    pub fn new(first_seq: u64) -> Self {
        Self {
            next: first_seq,
            waiting_for_key: false,
            queued: BTreeMap::new(),
        }
    }

    pub fn push(&mut self, seq: u64, keyframe: bool, frame: T, now: Instant) -> Batch<T> {
        if keyframe && seq >= self.next {
            self.next = seq;
            self.waiting_for_key = false;
            self.queued.retain(|&n, _| n > seq);
            return self.drain(seq, Some(frame), now);
        }
        self.insert(seq, Some(frame), now)
    }

    pub fn reset(&mut self, seq: u64, now: Instant) -> Batch<T> {
        self.insert(seq, None, now)
    }

    fn insert(&mut self, seq: u64, frame: Option<T>, now: Instant) -> Batch<T> {
        let batch = self.poll(now);
        if seq < self.next || self.queued.contains_key(&seq) {
            return batch;
        }
        // During recovery only the tail can still depend on a keyframe in
        // flight. Evict stale deltas without re-requesting that keyframe.
        if self.waiting_for_key {
            self.queued.insert(seq, (now, frame));
            if self.queued.len() > MAX_PENDING {
                self.queued.pop_first();
            }
            return batch;
        }
        if seq > self.next && self.queued.len() >= MAX_PENDING {
            return self.lost();
        }
        let mut drained = self.drain(seq, frame, now);
        drained.request_keyframe |= batch.request_keyframe;
        drained
    }

    fn drain(&mut self, seq: u64, frame: Option<T>, now: Instant) -> Batch<T> {
        let mut batch = Batch {
            ready: Vec::new(),
            request_keyframe: false,
        };
        self.queued.insert(seq, (now, frame));
        while !self.waiting_for_key {
            let Some((_, frame)) = self.queued.remove(&self.next) else {
                break;
            };
            self.next = self.next.saturating_add(1);
            let Some(frame) = frame else {
                self.waiting_for_key = true;
                batch.request_keyframe = true;
                break;
            };
            batch.ready.push(frame);
        }
        batch
    }

    pub fn poll(&mut self, now: Instant) -> Batch<T> {
        if !self.waiting_for_key
            && self
                .queued
                .values()
                .any(|(arrival, _)| now.saturating_duration_since(*arrival) >= WAIT)
        {
            self.next = self.next.saturating_add(1);
            self.waiting_for_key = true;
            return Batch {
                ready: Vec::new(),
                request_keyframe: true,
            };
        }
        Batch {
            ready: Vec::new(),
            request_keyframe: false,
        }
    }

    /// Decoder failure or a stream reset before the sequence could be read.
    pub fn lost(&mut self) -> Batch<T> {
        self.queued.clear();
        self.waiting_for_key = true;
        Batch {
            ready: Vec::new(),
            request_keyframe: true,
        }
    }
}
