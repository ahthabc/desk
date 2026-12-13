use desk_codec::{Keyframes, RateControl, Reorder};
use std::time::{Duration, Instant};

#[test]
fn budget_counts_bytes_and_only_extends_large_keyframes() {
    let rate = RateControl::default();
    assert_eq!((rate.bitrate(), rate.fps()), (2_000_000, 30));
    assert!(!rate.backlogged(50_000));
    assert!(rate.backlogged(50_001));
    assert_eq!(rate.deadline(250_000, false), Duration::from_secs(1));
    assert_eq!(rate.deadline(80_000, true), Duration::from_secs(1));
    assert_eq!(rate.deadline(125_000, true), Duration::from_millis(1500));
}

#[test]
fn congestion_adjusts_only_after_threshold_and_clean_streak() {
    let mut rate = RateControl::default();
    for _ in 0..4 {
        rate.update(0, 30);
    }
    rate.update(6, 30);
    assert_eq!(rate.bitrate(), 2_000_000);
    for _ in 0..4 {
        rate.update(0, 30);
    }
    assert_eq!(rate.bitrate(), 2_000_000);
    rate.update(0, 30);
    assert_eq!(rate.bitrate(), 2_200_000);
    rate.update(7, 30);
    assert_eq!((rate.bitrate(), rate.fps()), (1_540_000, 30));
    for _ in 0..5 {
        rate.update(7, 30);
    }
    assert_eq!((rate.bitrate(), rate.fps()), (300_000, 30));
    rate.update(1, 30);
    assert!(rate.fps() < 30);
    for _ in 0..30 {
        rate.update(8, 30);
    }
    assert_eq!((rate.bitrate(), rate.fps()), (300_000, 5));
    for _ in 0..300 {
        rate.update(0, rate.fps());
    }
    assert_eq!((rate.bitrate(), rate.fps()), (8_000_000, 30));
}

#[test]
fn repeated_requests_are_coalesced_but_survive_cooldown() {
    let mut keys = Keyframes::default();
    let t = Instant::now();
    assert!(keys.take(t));
    assert!(!keys.pending());
    for _ in 0..8 {
        keys.request();
    }
    assert!(!keys.take(t + Duration::from_millis(999)));
    assert!(keys.pending());
    assert!(keys.take(t + Duration::from_secs(1)));
    assert!(!keys.take(t + Duration::from_secs(2)));
}

#[test]
fn a_duplicate_does_not_replace_or_replay_a_frame() {
    let t = Instant::now();
    let mut frames = Reorder::new(1);
    assert_eq!(frames.push(1, true, 1, t).ready, [1]);
    assert!(frames.push(3, false, 3, t).ready.is_empty());
    assert!(frames.push(3, false, 99, t).ready.is_empty());
    assert!(!frames.poll(t + Duration::from_millis(99)).request_keyframe);
    assert_eq!(
        frames
            .push(2, false, 2, t + Duration::from_millis(99))
            .ready,
        [2, 3]
    );
    assert!(frames.push(2, true, 2, t).ready.is_empty());
    assert!(!frames.reset(3, t).request_keyframe);
}

#[test]
fn a_later_keyframe_skips_the_wait_and_releases_its_dependents() {
    let t = Instant::now();
    let mut frames = Reorder::new(2);
    frames.push(3, false, 3, t);
    frames.push(5, false, 5, t);
    let batch = frames.push(4, true, 4, t);
    assert_eq!(batch.ready, [4, 5]);
    assert!(!batch.request_keyframe);
    assert!(!frames.poll(t + Duration::from_secs(1)).request_keyframe);
}

#[test]
fn timeout_uses_first_arrival_and_waits_for_a_new_keyframe() {
    let t = Instant::now();
    let mut frames = Reorder::new(2);
    frames.push(5, false, 5, t);
    frames.push(3, false, 3, t + Duration::from_millis(90));
    let now = t + Duration::from_millis(100);
    assert!(frames.poll(now).request_keyframe);
    assert!(frames.push(2, false, 2, now).ready.is_empty());
    assert!(frames.push(6, false, 6, now).ready.is_empty());
    assert_eq!(frames.push(7, true, 7, now).ready, [7]);
    assert_eq!(frames.push(8, false, 8, now).ready, [8]);
    assert!(frames.reset(9, now).request_keyframe);
    assert!(frames.push(10, false, 10, now).ready.is_empty());
    assert_eq!(frames.push(11, true, 11, now).ready, [11]);
    assert!(frames.lost().request_keyframe);
    assert!(frames.push(12, false, 12, now).ready.is_empty());
}

#[test]
fn a_reset_ahead_of_an_older_stream_preserves_decodable_frames() {
    let t = Instant::now();
    let mut frames = Reorder::new(2);
    assert!(!frames.reset(3, t).request_keyframe);
    let batch = frames.push(2, false, 2, t);
    assert_eq!(batch.ready, [2]);
    assert!(batch.request_keyframe);
    frames.push(5, false, 5, t);
    assert_eq!(frames.push(4, true, 4, t).ready, [4, 5]);
}

#[test]
fn late_arrival_cannot_extend_a_gap_when_poll_is_delayed() {
    let t = Instant::now();
    let mut frames = Reorder::new(2);
    frames.push(3, false, 3, t);
    let batch = frames.push(2, false, 2, t + Duration::from_millis(101));
    assert!(batch.ready.is_empty());
    assert!(batch.request_keyframe);
}

#[test]
fn a_keyframe_delayed_by_retransmission_is_still_a_recovery_point() {
    let t = Instant::now();
    let mut frames = Reorder::new(2);
    assert!(frames.reset(2, t).request_keyframe);
    frames.push(4, false, 4, t);
    let batch = frames.push(3, true, 3, t + Duration::from_millis(200));
    assert_eq!(batch.ready, [3, 4]);
    assert!(!batch.request_keyframe);
}

#[test]
fn late_deltas_while_waiting_do_not_create_a_request_loop() {
    let mut frames = Reorder::new(1);
    let t = Instant::now();
    assert!(frames.reset(1, t).request_keyframe);
    for seq in 2..=30 {
        let batch = frames.push(seq, false, seq, t);
        assert!(!batch.request_keyframe);
        assert!(batch.ready.is_empty());
    }
    assert_eq!(frames.push(31, true, 31, t).ready, [31]);
}
