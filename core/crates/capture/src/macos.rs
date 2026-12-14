use super::*;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

/// A fresh process has seen an accessibility grant that this one, still
/// holding the answer from its start, cannot.
static LATE_ACCESSIBILITY: AtomicBool = AtomicBool::new(false);

pub fn accessibility_granted_late() {
    LATE_ACCESSIBILITY.store(true, Ordering::Relaxed);
}

/// Lock the console user's screen now. False when the system offers no way.
pub fn lock_screen_now() -> bool {
    unsafe { desk_lock_screen() != 0 }
}

/// Screen recording in bit 0 and accessibility in bit 1, as this process sees
/// them. Never prompts.
pub fn permissions() -> i32 {
    unsafe { desk_permissions(0) }.max(0)
}

unsafe extern "C" {
    fn desk_console(asid: u32, uid: u32, locked: *mut i32) -> u32;
    fn desk_permissions(prompt: i32) -> i32;
    fn desk_lock_screen() -> i32;
    fn desk_dimensions(w: *mut u32, h: *mut u32) -> u32;
    fn desk_filter(display: u32) -> *mut c_void;
    fn desk_free_filter(filter: *mut c_void);
    fn desk_pixels(filter: *mut c_void, w: u32, h: u32, dst: *mut u8) -> i32;
}

fn console(asid: u32, uid: u32) -> (Option<u64>, Option<bool>) {
    let mut locked = -1;
    let id = unsafe { desk_console(asid, uid, &mut locked) };
    (
        (id != 0).then_some(id as u64),
        match locked {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
    )
}
pub fn session_id() -> Option<u64> {
    console(0, 0).0
}
/// Arguments come from the accepted socket's LOCAL_PEERTOKEN.
pub fn peer_session(asid: u32, uid: u32) -> Option<u64> {
    if asid == 0 {
        return None;
    }
    console(asid, uid).0
}
pub(crate) fn check(prompt: bool) -> (Option<u64>, AgentStatus) {
    let (id, locked) = console(0, 0);
    if id.is_none() {
        return (None, guard::probe(id, locked, None));
    }
    let flags = unsafe { desk_permissions(i32::from(prompt && locked == Some(false))) };
    if flags < 0 {
        return (id, unsupported());
    }
    (
        id,
        guard::probe(
            id,
            locked,
            Some((
                flags & 1 != 0,
                flags & 2 != 0 || LATE_ACCESSIBILITY.load(Ordering::Relaxed),
            )),
        ),
    )
}
fn display() -> Result<(u32, u32, u32)> {
    let (mut w, mut h) = (0, 0);
    let id = unsafe { desk_dimensions(&mut w, &mut h) };
    ensure!(id != 0, "no primary display");
    Ok((id, w, h))
}
pub fn dimensions() -> Result<(u32, u32)> {
    let (_, w, h) = display()?;
    Ok((w, h))
}
pub(crate) struct Source {
    display: u32,
    filter: NonNull<c_void>,
}
impl Source {
    pub fn new() -> Result<Self> {
        let (display, _, _) = display()?;
        let filter = NonNull::new(unsafe { desk_filter(display) })
            .context("ScreenCaptureKit display filter")?;
        Ok(Self { display, filter })
    }
    pub fn read(&mut self, _force: bool) -> Result<Option<Pixels>> {
        let (id, width, height) = display()?;
        ensure!(self.display == id, "primary display changed");
        let mut bgra = vec![0; pixel_bytes(width, height)?];
        // The synchronous wrapper copies exactly width * height packed pixels.
        ensure!(
            unsafe { desk_pixels(self.filter.as_ptr(), width, height, bgra.as_mut_ptr()) } != 0,
            "ScreenCaptureKit capture failed"
        );
        Ok(Some(Pixels {
            width,
            height,
            bgra,
        }))
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe { desk_free_filter(self.filter.as_ptr()) }
    }
}
