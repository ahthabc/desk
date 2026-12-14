use super::*;
use std::{ffi::c_void, ptr::null_mut};

#[repr(C)]
#[derive(Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
struct Rect {
    origin: Point,
    size: Point,
}
type EventRef = *mut c_void;
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(id: u32) -> Rect;
    fn CGEventCreate(src: EventRef) -> EventRef;
    fn CGEventGetLocation(event: EventRef) -> Point;
    fn CGEventCreateKeyboardEvent(src: EventRef, code: u16, down: bool) -> EventRef;
    fn CGEventCreateMouseEvent(src: EventRef, kind: u32, point: Point, button: u32) -> EventRef;
    fn CGEventCreateScrollWheelEvent(
        src: EventRef,
        units: u32,
        wheels: u32,
        dy: i32,
        ...
    ) -> EventRef;
    fn CGEventPost(tap: u32, event: EventRef);
    fn CGEventSetFlags(event: EventRef, flags: u64);
    fn CFRelease(object: EventRef);
}

fn modifier(key: Control) -> u64 {
    match key {
        Control::Key(56 | 60) => 1 << 17,
        Control::Key(59 | 62) => 1 << 18,
        Control::Key(58 | 61) => 1 << 19,
        Control::Key(55 | 54) => 1 << 20,
        _ => 0,
    }
}

// kCGHIDEventTap and kCGSessionEventTap. The lock screen's password field
// takes secure input, which events posted into the user session do not reach.
const HID_TAP: u32 = 0;
const SESSION_TAP: u32 = 1;

fn tap(access: Access) -> u32 {
    match access {
        Access::LockScreen => HID_TAP,
        Access::Desktop => SESSION_TAP,
    }
}

pub(super) struct Device(u32);
impl Device {
    pub fn new(access: Access) -> Result<Self> {
        Ok(Self(tap(access)))
    }
    pub fn send(&mut self, action: Action, held: &[Control]) -> Result<()> {
        // CGEvent locations are in display points, independent of Retina scale.
        // Every created event is posted synchronously and released exactly once.
        unsafe {
            let mut flags = held
                .iter()
                .filter(|&&key| action != Action::Toggle(key, false))
                .fold(0, |f, &key| f | modifier(key));
            let bounds = CGDisplayBounds(CGMainDisplayID());
            let event = match action {
                Action::Move(x, y) => {
                    let point = Point {
                        x: bounds.origin.x
                            + f64::from(
                                keys::position(x, bounds.size.x as u32).context("no display")?,
                            ),
                        y: bounds.origin.y
                            + f64::from(
                                keys::position(y, bounds.size.y as u32).context("no display")?,
                            ),
                    };
                    let (kind, button) = held
                        .iter()
                        .rev()
                        .find_map(|key| match key {
                            Control::Button(1) => Some((6, 0)),
                            Control::Button(2) => Some((7, 1)),
                            Control::Button(3) => Some((27, 2)),
                            _ => None,
                        })
                        .unwrap_or((5, 0));
                    CGEventCreateMouseEvent(null_mut(), kind, point, button)
                }
                Action::Toggle(Control::Key(code), down) => {
                    if down {
                        flags |= modifier(Control::Key(code));
                    }
                    CGEventCreateKeyboardEvent(null_mut(), code, down)
                }
                Action::Toggle(Control::Button(button), down) => {
                    let current = CGEventCreate(null_mut());
                    ensure!(!current.is_null(), "cannot query pointer");
                    let point = CGEventGetLocation(current);
                    CFRelease(current);
                    let kind = match button {
                        1 => 1,
                        2 => 3,
                        _ => 25,
                    } + u32::from(!down);
                    CGEventCreateMouseEvent(null_mut(), kind, point, u32::from(button - 1))
                }
                Action::Wheel(dx, dy) => CGEventCreateScrollWheelEvent(
                    null_mut(),
                    1,
                    2,
                    dy.round() as i32,
                    dx.round() as i32,
                ),
            };
            ensure!(!event.is_null(), "cannot create CGEvent");
            CGEventSetFlags(event, flags);
            CGEventPost(self.0, event);
            CFRelease(event);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tap_tests {
    use super::*;

    #[test]
    fn only_the_lock_screen_posts_at_the_hid_level() {
        assert_eq!(tap(Access::LockScreen), HID_TAP);
        assert_eq!(tap(Access::Desktop), SESSION_TAP);
    }
}
