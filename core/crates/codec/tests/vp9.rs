#![cfg(feature = "vp9")]

use desk_codec::{Keyframes, Pixels, Reorder, Vp9Decoder, Vp9Encoder, dimensions};
use std::time::{Duration, Instant};

fn screen(width: u32, height: u32, pixel: [u8; 4]) -> Pixels {
    Pixels {
        width,
        height,
        bgra: pixel.repeat((width * height) as usize),
    }
}

#[test]
fn dimensions_fit_landscape_portrait_and_odd_screens_without_upscaling() {
    assert_eq!(dimensions(3840, 2160), (1920, 1080));
    assert_eq!(dimensions(3440, 1440), (1920, 804));
    assert_eq!(dimensions(1440, 2560), (608, 1080));
    assert_eq!(dimensions(801, 601), (801, 601));
    assert_eq!(dimensions(u32::MAX, 8), (1920, 1));
}

#[test]
fn vp9_resamples_the_entire_desktop_and_preserves_bgra_channels() -> anyhow::Result<()> {
    let mut frame = screen(130, 66, [20, 50, 220, 0]);
    frame.bgra[130 * 4 * 34..].copy_from_slice(&[200, 130, 10, 0].repeat(130 * 32));
    let mut encoder = Vp9Encoder::new(65, 33)?;
    let first = encoder.encode(&frame, false, 2_000_000, 30)?;
    assert!(first.keyframe);
    // Uncompressed VP9 keyframe sync code after the profile 0 header byte.
    assert_eq!(&first.data[1..4], &[0x49, 0x83, 0x42]);
    let mut decoder = Vp9Decoder::new()?;
    let pixels = decoder.decode(&first.data)?;
    assert_eq!(
        (pixels.width, pixels.height, pixels.bgra.len()),
        (65, 33, 65 * 33 * 4)
    );
    for (actual, expected) in [
        (&pixels.bgra[..4], [20, 50, 220, 255]),
        (&pixels.bgra[pixels.bgra.len() - 4..], [200, 130, 10, 255]),
    ] {
        assert!(
            actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) < 10),
            "{actual:?}"
        );
    }
    let second = encoder.encode(&frame, false, 300_000, 5)?;
    assert!(!second.keyframe);
    decoder.decode(&second.data)?;
    let mut other = Vp9Encoder::new(100, 50)?;
    let resized = decoder.decode(&other.encode(&frame, true, 8_000_000, 30)?.data)?;
    assert_eq!((resized.width, resized.height), (100, 50));
    Ok(())
}

#[test]
fn invalid_geometry_pixels_rate_and_packets_are_rejected() -> anyhow::Result<()> {
    assert!(Vp9Encoder::new(1921, 1080).is_err());
    assert!(Vp9Encoder::new(10, 0).is_err());
    let mut encoder = Vp9Encoder::new(160, 90)?;
    let mut frame = screen(160, 90, [0; 4]);
    assert!(encoder.encode(&frame, true, 0, 30).is_err());
    assert!(encoder.encode(&frame, true, 300_000, 31).is_err());
    frame.bgra.pop();
    assert!(encoder.encode(&frame, true, 300_000, 30).is_err());
    frame.width = u32::MAX;
    frame.height = u32::MAX;
    assert!(encoder.encode(&frame, true, 300_000, 30).is_err());
    let mut decoder = Vp9Decoder::new()?;
    assert!(decoder.decode(&[]).is_err());
    assert!(decoder.decode(&[0xff; 64]).is_err());
    Ok(())
}

#[test]
fn dropping_the_last_change_recovers_without_another_change() -> anyhow::Result<()> {
    let mut encoder = Vp9Encoder::new(64, 64)?;
    let mut decoder = Vp9Decoder::new()?;
    let t = Instant::now();
    let mut keys = Keyframes::default();
    let mut receiver = Reorder::new(1);
    let image = screen(64, 64, [0, 0, 0, 255]);
    let first = encoder.encode(&image, keys.take(t), 2_000_000, 30)?;
    for packet in receiver.push(1, first.keyframe, first, t).ready {
        assert!(decoder.decode(&packet.data)?.bgra[0] < 10);
    }
    let changed = screen(64, 64, [255; 4]);
    let delta = encoder.encode(&changed, false, 2_000_000, 30)?;
    assert!(!delta.keyframe);
    let reset = receiver.reset(2, t);
    assert!(reset.request_keyframe);
    keys.request();
    let now = t + Duration::from_secs(1);
    let fresh = encoder.encode(&changed, keys.take(now), 2_000_000, 30)?;
    assert!(fresh.keyframe);
    let batch = receiver.push(3, fresh.keyframe, fresh, now);
    assert_eq!(batch.ready.len(), 1);
    assert!(decoder.decode(&batch.ready[0].data)?.bgra[0] > 245);
    Ok(())
}

#[test]
fn the_decoder_accepts_the_full_negotiated_size_range() -> anyhow::Result<()> {
    let mut decoder = Vp9Decoder::new()?;
    for (w, h) in [(1, 1), (1920, 1080)] {
        let mut encoder = Vp9Encoder::new(w, h)?;
        let source = screen(w, h, [40, 80, 120, 255]);
        let packet = encoder.encode(&source, true, 2_000_000, 30)?;
        let decoded = decoder.decode(&packet.data)?;
        assert_eq!((decoded.width, decoded.height), (w, h));
        assert_eq!(decoded.bgra.len(), source.bgra.len());
    }
    Ok(())
}
