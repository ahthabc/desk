use crate::{
    Decoder, Encoded, Encoder, MAX_HEIGHT, MAX_WIDTH, Pixels,
    flow::{MAX_BITRATE, MAX_FPS, MIN_BITRATE, MIN_FPS},
};
use anyhow::{Context, Result, ensure};
use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};

unsafe extern "C" {
    fn desk_vpx_encoder(w: u32, h: u32) -> *mut c_void;
    fn desk_vpx_decoder() -> *mut c_void;
    fn desk_vpx_free(ctx: *mut c_void);
    fn desk_vpx_encode(
        ctx: *mut c_void,
        src: *const u8,
        w: u32,
        h: u32,
        force: c_int,
        bitrate: u32,
        fps: u32,
        bytes: *mut *const u8,
        len: *mut usize,
        key: *mut c_int,
    ) -> c_int;
    fn desk_vpx_decode(
        ctx: *mut c_void,
        src: *const u8,
        len: u32,
        w: *mut u32,
        h: *mut u32,
    ) -> c_int;
    fn desk_vpx_bgra(ctx: *const c_void, dst: *mut u8);
}

struct ContextPtr(NonNull<c_void>);

// SAFETY: The instance owns its libvpx context. Calls are synchronous,
// require exclusive access and do not retain any rust-owned buffers.
unsafe impl Send for ContextPtr {}
impl Drop for ContextPtr {
    fn drop(&mut self) {
        // SAFETY: Only initialized contexts are wrapped, never cloned.
        unsafe {
            desk_vpx_free(self.0.as_ptr());
        }
    }
}

pub struct Vp9Encoder(ContextPtr);

impl Vp9Encoder {
    pub fn new(w: u32, h: u32) -> Result<Self> {
        ensure!(
            (1..=MAX_WIDTH).contains(&w) && (1..=MAX_HEIGHT).contains(&h),
            "invalid VP9 dimensions"
        );
        // SAFETY: w and h satisfy the allocation limits above.
        let ptr = unsafe { desk_vpx_encoder(w, h) };
        Ok(Self(ContextPtr(
            NonNull::new(ptr).context("VP9 encoder initialization failed")?,
        )))
    }

    pub fn encode(
        &mut self,
        frame: &Pixels,
        force: bool,
        bitrate: u32,
        fps: u32,
    ) -> Result<Encoded> {
        let expected = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|n| n.checked_mul(4));
        ensure!(
            !frame.bgra.is_empty() && expected == Some(frame.bgra.len()),
            "invalid packed BGRA frame"
        );
        ensure!(
            (MIN_BITRATE..=MAX_BITRATE).contains(&bitrate) && (MIN_FPS..=MAX_FPS).contains(&fps),
            "invalid encoding rate"
        );
        let (mut bytes, mut len, mut key) = (ptr::null(), 0, 0);
        // SAFETY: The full input buffer was validated and all out parameters
        // are writable. The returned packet lives until the next codec call.
        let status = unsafe {
            desk_vpx_encode(
                self.0.0.as_ptr(),
                frame.bgra.as_ptr(),
                frame.width,
                frame.height,
                force.into(),
                bitrate,
                fps,
                &mut bytes,
                &mut len,
                &mut key,
            )
        };
        ensure!(
            status == 0 && !bytes.is_null() && len > 0 && len <= isize::MAX as usize,
            "VP9 encoding failed"
        );
        // SAFETY: Copy the codec-owned packet while exclusively borrowed.
        let data = unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec();
        Ok(Encoded {
            keyframe: key != 0,
            data,
        })
    }
}

impl Encoder for Vp9Encoder {
    fn encode(&mut self, frame: &Pixels, force: bool, bitrate: u32, fps: u32) -> Result<Encoded> {
        self.encode(frame, force, bitrate, fps)
    }
}

pub struct Vp9Decoder(ContextPtr);
impl Vp9Decoder {
    pub fn new() -> Result<Self> {
        // SAFETY: The constructor returns a unique owned pointer or null.
        let ptr = unsafe { desk_vpx_decoder() };
        Ok(Self(ContextPtr(
            NonNull::new(ptr).context("VP9 decoder initialization failed")?,
        )))
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Pixels> {
        ensure!(!data.is_empty(), "empty VP9 packet");
        let (mut width, mut height) = (MAX_WIDTH, MAX_HEIGHT);
        // SAFETY: Valid packet slice and writable limits. The decoded image
        // belongs to this context until the next libvpx call.
        let status = unsafe {
            desk_vpx_decode(
                self.0.0.as_ptr(),
                data.as_ptr(),
                data.len().try_into()?,
                &mut width,
                &mut height,
            )
        };
        ensure!(
            status == 0 && (1..=MAX_WIDTH).contains(&width) && (1..=MAX_HEIGHT).contains(&height),
            "invalid VP9 frame"
        );
        let mut bgra = vec![0; (width * height * 4) as usize];
        // SAFETY: Exact capacity for the dimensions returned by decode above.
        unsafe { desk_vpx_bgra(self.0.0.as_ptr(), bgra.as_mut_ptr()) };
        Ok(Pixels {
            width,
            height,
            bgra,
        })
    }
}

impl Decoder for Vp9Decoder {
    fn decode(&mut self, data: &[u8]) -> Result<Pixels> {
        self.decode(data)
    }
}
