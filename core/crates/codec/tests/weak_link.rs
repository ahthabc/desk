#![cfg(feature = "vp9")]
//! Deterministic transport simulation. Every stream uses actual VP9 payloads.
//! Serialize at 500 kbit/s, lose one packet in twenty, reserve capacity for
//! its retransmission and delay that stream's completion by one 200 ms RTT.
//! This exercises desktop policy, not QUIC's congestion controller.
use desk_codec::{Encoded, Keyframes, Pixels, RateControl, Reorder, Vp9Decoder, Vp9Encoder};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const ONE_WAY_MS: u64 = 100;
const US_PER_BYTE: u64 = 16;

#[derive(Default)]
struct Link {
    free_us: u64,
    packets: usize,
    arrivals: BTreeMap<(u64, u64), Encoded>,
}

impl Link {
    fn backlog(&self, ms: u64) -> usize {
        self.free_us.saturating_sub(ms * 1000).div_ceil(US_PER_BYTE) as usize
    }

    fn send(&mut self, ms: u64, seq: u64, packet: Encoded) {
        let mut arrived = 0;
        self.free_us = self.free_us.max(ms * 1000);
        for chunk in packet.data.chunks(1200) {
            self.packets += 1;
            let duration = chunk.len() as u64 * US_PER_BYTE;
            self.free_us += duration;
            let mut flight = ONE_WAY_MS;
            if self.packets % 20 == 0 {
                self.free_us += duration;
                flight += ONE_WAY_MS * 2;
            }
            arrived = arrived.max(self.free_us.div_ceil(1000) + flight);
        }
        self.arrivals.insert((arrived, seq), packet);
    }
}

#[test]
fn minute_of_loss_and_retransmission_keeps_updating_without_a_keyframe_loop() -> anyhow::Result<()>
{
    let mut encoder = Vp9Encoder::new(160, 96)?;
    let mut decoder = Vp9Decoder::new()?;
    let mut rate = RateControl::default();
    let mut forced = Keyframes::default();
    let mut frames = Reorder::new(1);
    let mut link = Link::default();
    let mut image = Pixels {
        width: 160,
        height: 96,
        bgra: vec![255; 160 * 96 * 4],
    };
    let mut noise = 1u32;
    let start = Instant::now();
    let (mut sent, mut keys, mut dropped, mut tick) = (0, 0, 0, 0);
    let mut last_key = None;
    let mut feedback = None;
    let mut updates = [0; 12];
    let mut previous = None;
    let mut throttled = false;
    for ms in 0..60_000 {
        let now = start + Duration::from_millis(ms);
        if feedback == Some(ms) {
            forced.request();
            feedback = None;
        }
        if ms > 0 && ms % 1000 == 0 {
            rate.update(dropped, rate.fps());
            throttled |= rate.bitrate() < 2_000_000;
            dropped = 0;
            tick = 0;
        }
        if ms % 1000 == tick * 1000 / rate.fps() as u64 {
            tick += 1;
            if rate.backlogged(link.backlog(ms)) {
                dropped += 1;
            } else {
                let force = forced.take(now);
                if !forced.pending() {
                    // A changing grayscale desktop avoids dependence on a media fixture.
                    for px in image.bgra.chunks_exact_mut(4) {
                        noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                        px[..3].fill((noise >> 24) as u8);
                    }
                    let packet = encoder.encode(&image, force, rate.bitrate(), rate.fps())?;
                    sent += 1;
                    if packet.keyframe {
                        if let Some((time, prev)) = last_key {
                            assert!(ms >= time + 1000 && sent > prev + 1);
                        }
                        last_key = Some((ms, sent));
                        keys += 1;
                    }
                    link.send(ms, sent, packet);
                }
            }
        }
        if frames.poll(now).request_keyframe {
            feedback.get_or_insert(ms + ONE_WAY_MS);
        }
        while link.arrivals.keys().next().is_some_and(|(at, _)| *at <= ms) {
            let ((_, seq), packet) = link.arrivals.pop_first().unwrap();
            let batch = frames.push(seq, packet.keyframe, packet, now);
            if batch.request_keyframe {
                feedback.get_or_insert(ms + ONE_WAY_MS);
            }
            for ready in batch.ready {
                let pixels = decoder.decode(&ready.data)?;
                if previous.as_ref() != Some(&pixels.bgra) {
                    updates[(ms / 5000) as usize] += 1;
                }
                previous = Some(pixels.bgra);
            }
        }
    }
    eprintln!("sent {sent}, keyframes {keys}, updates per 5s {updates:?}");
    assert!(throttled && link.packets > 100);
    assert!(keys > 1 && keys <= 60 && keys * 5 < sent);
    assert!(updates.iter().all(|&n| n > 0));
    Ok(())
}
