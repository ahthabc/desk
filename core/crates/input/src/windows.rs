use super::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                dwFlags: flags,
                mouseData: data as u32,
                ..Default::default()
            },
        },
    }
}
pub(super) struct Device;
impl Device {
    pub fn new(_access: Access) -> Result<Self> {
        Ok(Self)
    }
    pub fn send(&mut self, action: Action, _held: &[Control]) -> Result<()> {
        let mut events = Vec::with_capacity(2);
        match action {
            Action::Move(x, y) => {
                // Without VIRTUALDESK SendInput maps 0..65535 to the primary monitor.
                events.push(mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                    keys::position(x, 65536).context("bad x")? as i32,
                    keys::position(y, 65536).context("bad y")? as i32,
                    0,
                ));
            }
            Action::Toggle(Control::Key(key), down) => {
                let mut flags = KEYEVENTF_SCANCODE;
                if key >> 8 == 0xe0 {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !down {
                    flags |= KEYEVENTF_KEYUP;
                }
                events.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wScan: key & 255,
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                });
            }
            Action::Toggle(Control::Button(button), down) => {
                let flags = match (button, down) {
                    (1, true) => MOUSEEVENTF_LEFTDOWN,
                    (1, false) => MOUSEEVENTF_LEFTUP,
                    (2, true) => MOUSEEVENTF_RIGHTDOWN,
                    (2, false) => MOUSEEVENTF_RIGHTUP,
                    (_, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (_, false) => MOUSEEVENTF_MIDDLEUP,
                };
                events.push(mouse(flags, 0, 0, 0));
            }
            Action::Wheel(dx, dy) => {
                for (value, flag) in [(dx, MOUSEEVENTF_HWHEEL), (dy, MOUSEEVENTF_WHEEL)] {
                    if value != 0.0 {
                        events.push(mouse(flag, 0, 0, (value * 120.).round() as i32));
                    }
                }
            }
        }
        if !events.is_empty() {
            let sent = unsafe { SendInput(&events, size_of::<INPUT>() as i32) };
            ensure!(sent as usize == events.len(), "SendInput rejected event");
        }
        Ok(())
    }
}
