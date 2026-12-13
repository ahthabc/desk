mod flow;
pub use flow::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Encoded {
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[cfg(feature = "vp9")]
mod vp9;
#[cfg(feature = "vp9")]
pub use vp9::{Vp9Decoder, Vp9Encoder};

const MAX_WIDTH: u32 = 1920;
const MAX_HEIGHT: u32 = 1080;

/// Fit the initial screen into 1080p. VP9 can represent odd dimensions.
pub fn dimensions(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    if w <= MAX_WIDTH && h <= MAX_HEIGHT {
        return (w, h);
    }
    let (w, h) = (w as u64, h as u64);
    let (mw, mh) = (MAX_WIDTH as u64, MAX_HEIGHT as u64);
    if w * mh >= h * mw {
        (MAX_WIDTH, ((h * mw + w / 2) / w).max(1) as u32)
    } else {
        (((w * mh + h / 2) / h).max(1) as u32, MAX_HEIGHT)
    }
}

pub trait Encoder: Send {
    fn encode(
        &mut self,
        frame: &Pixels,
        force: bool,
        bitrate: u32,
        fps: u32,
    ) -> anyhow::Result<Encoded>;
}

pub trait Decoder: Send {
    fn decode(&mut self, data: &[u8]) -> anyhow::Result<Pixels>;
}
