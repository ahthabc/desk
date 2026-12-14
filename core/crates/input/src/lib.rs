//! Input for an authorized CONTROL worker. Authorization and epoch checks
//! precede this API. Never release keys that this instance did not press.
use anyhow::{Context, Result, ensure};
use desk_capture::Scope;
use desk_proto::v1::{InputEvent, input_event::Event};

mod keys;
pub use keys::windows_scan_code;
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod platform;
#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Control {
    Key(u16),
    Button(u8),
}
#[derive(Debug, PartialEq, Clone, Copy)]
enum Action {
    Toggle(Control, bool),
    Move(f32, f32),
    Wheel(f32, f32),
}

/// Query the platform mapping before queueing IPC. No native device is opened.
pub fn supports_key(usage: u32) -> bool {
    keys::key_code(usage).is_some()
}

fn parse(event: &InputEvent) -> Result<Action> {
    Ok(match event.event.as_ref().context("missing input event")? {
        Event::MouseMove(m) => {
            ensure!(
                (0.0..=1.0).contains(&m.x) && (0.0..=1.0).contains(&m.y),
                "invalid pointer position"
            );
            Action::Move(m.x, m.y)
        }
        Event::MouseButton(b) => {
            ensure!((1..=3).contains(&b.button), "invalid button");
            Action::Toggle(Control::Button(b.button as u8), b.down)
        }
        Event::MouseWheel(w) => {
            ensure!(
                w.dx.abs() <= 120.0 && w.dy.abs() <= 120.0,
                "invalid wheel delta"
            );
            Action::Wheel(w.dx, w.dy)
        }
        Event::RequestSas(_) => anyhow::bail!("security request is not ordinary input"),
        Event::Key(k) => {
            let code = keys::key_code(k.usb_hid_usage).context("unsupported keyboard usage")?;
            Action::Toggle(Control::Key(code), k.down)
        }
    })
}

#[derive(Default)]
struct Held(Vec<Control>);
impl Held {
    fn send(
        &mut self,
        a: Action,
        mut send: impl FnMut(Action, &[Control]) -> Result<()>,
    ) -> Result<()> {
        if let Action::Toggle(key, down) = a {
            let index = self.0.iter().position(|k| *k == key);
            if !down && index.is_none() {
                return Ok(());
            }
            send(a, &self.0)?;
            match (down, index) {
                (true, None) => self.0.push(key),
                (false, Some(i)) => {
                    self.0.remove(i);
                }
                _ => {}
            }
        } else {
            send(a, &self.0)?;
        }
        Ok(())
    }

    fn release(&mut self, mut send: impl FnMut(Action, &[Control]) -> Result<()>) {
        while let Some(key) = self.0.pop() {
            let _ = send(Action::Toggle(key, false), &self.0);
        }
    }
}

pub struct Input {
    scope: Scope,
    session: u64,
    device: platform::Device,
    held: Held,
}
impl Input {
    /// The keys belong to one desktop: the login worker's session, or the one secure
    /// desktop the secure worker is attached to (secure desktop design 3.4).
    pub fn new(scope: Scope) -> Result<Self> {
        let session = desk_capture::active_session(scope)?;
        Ok(Self {
            scope,
            session,
            device: platform::Device::new()?,
            held: Held::default(),
        })
    }
    pub fn apply(&mut self, event: &InputEvent) -> Result<()> {
        let action = parse(event)?;
        ensure!(
            desk_capture::active_session(self.scope)? == self.session,
            "desktop changed"
        );
        self.held
            .send(action, |action, held| self.device.send(action, held))
    }
    pub fn release_all(&mut self) {
        self.held.release(|action, held| {
            // Never release onto another desktop: a login screen, a secure desktop the
            // login worker has no business on, or another user's session.
            ensure!(
                desk_capture::active_session(self.scope)? == self.session,
                "desktop changed"
            );
            self.device.send(action, held)
        });
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        self.release_all();
    }
}
