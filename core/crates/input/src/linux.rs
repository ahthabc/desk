use super::*;
use x11rb::{
    connection::Connection,
    protocol::{xproto::*, xtest::ConnectionExt as _},
    rust_connection::RustConnection,
};

pub(super) struct Device {
    conn: RustConnection,
    root: u32,
}
impl Device {
    pub fn new(_access: Access) -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        conn.xtest_get_version(2, 2)?.reply()?;
        Ok(Self { conn, root })
    }
    fn event(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.conn
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)?
            .check()?;
        Ok(())
    }
    pub fn send(&mut self, action: Action, _held: &[Control]) -> Result<()> {
        match action {
            Action::Move(x, y) => {
                let m = desk_capture::primary(&self.conn, self.root)?;
                let x = i32::from(m.x) + keys::position(x, m.width.into()).context("bad x")? as i32;
                let y =
                    i32::from(m.y) + keys::position(y, m.height.into()).context("bad y")? as i32;
                self.event(MOTION_NOTIFY_EVENT, 0, x.try_into()?, y.try_into()?)
            }
            Action::Toggle(Control::Key(key), down) => self.event(
                if down {
                    KEY_PRESS_EVENT
                } else {
                    KEY_RELEASE_EVENT
                },
                key.try_into()?,
                0,
                0,
            ),
            Action::Toggle(Control::Button(button), down) => {
                let code = match button {
                    1 => 1,
                    2 => 3,
                    _ => 2,
                };
                self.event(
                    if down {
                        BUTTON_PRESS_EVENT
                    } else {
                        BUTTON_RELEASE_EVENT
                    },
                    code,
                    0,
                    0,
                )
            }
            Action::Wheel(dx, dy) => {
                for (delta, button) in [
                    (dy, if dy > 0.0 { 4 } else { 5 }),
                    (dx, if dx > 0.0 { 7 } else { 6 }),
                ] {
                    for _ in 0..delta.abs().round() as usize {
                        self.conn.xtest_fake_input(
                            BUTTON_PRESS_EVENT,
                            button,
                            0,
                            self.root,
                            0,
                            0,
                            0,
                        )?;
                        self.conn.xtest_fake_input(
                            BUTTON_RELEASE_EVENT,
                            button,
                            0,
                            self.root,
                            0,
                            0,
                            0,
                        )?;
                    }
                }
                self.conn.flush()?;
                Ok(())
            }
        }
    }
}

#[test]
#[ignore = "requires a disposable Xvfb container"]
fn xvfb_moves_and_releases_keys() -> Result<()> {
    ensure!(
        std::env::var("DESK_TEST_XVFB")? == "1" && std::env::var("DISPLAY")? == ":99",
        "isolated Xvfb required"
    );
    let mut device = Device::new(Access::Desktop)?;
    device.send(Action::Move(1., 0.), &[])?;
    let pointer = device.conn.query_pointer(device.root)?.reply()?;
    assert_eq!((pointer.root_x, pointer.root_y), (799, 0));
    let mut held = Held::default();
    held.send(Action::Toggle(Control::Key(38), true), |action, h| {
        device.send(action, h)
    })?;
    assert_ne!(device.conn.query_keymap()?.reply()?.keys[4] & 64, 0);
    held.release(|a, h| device.send(a, h));
    assert_eq!(device.conn.query_keymap()?.reply()?.keys[4] & 64, 0);
    Ok(())
}
