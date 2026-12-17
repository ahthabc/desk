//! A polling C ABI. No foreign callbacks, borrowed pixel pointers, or Tokio
//! futures cross the boundary. See desk_ffi.h for buffer ownership.
mod ca;
mod client;
mod rdp;
mod video_log;
pub use rdp::desk_rdp_open;
#[cfg(test)]
mod tests;

use desk_codec::Pixels;
use desk_proto::v1::{input_event::Event, *};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    phase: &'static str,
    reason: &'static str,
    direct: bool,
    can_control: bool,
    width: u32,
    height: u32,
    rtt_ms: u32,
    fps: u32,
    frame: u64,
    generation: u64,
    public_key: String,
    reconnect_of: String,
    request: u64,
    /// The current desktop epoch is a Windows secure desktop (logon, lock or UAC).
    secure: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reply {
    Error {
        error: String,
    },
    Grant {
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "devicePublicKey")]
        device_public_key: String,
        #[serde(rename = "relayAddr")]
        relay_addr: String,
        #[serde(rename = "accessToken")]
        access_token: String,
        ticket: Ticket,
    },
}
#[derive(Deserialize)]
struct Ticket {
    ticket: String,
    signature: String,
}

#[derive(Default)]
struct State {
    info: Info,
    pixels: Option<Arc<Pixels>>,
    pending: Option<oneshot::Sender<Reply>>,
}

impl State {
    fn clear(&mut self, phase: &'static str, reason: &'static str) {
        self.pixels = None;
        self.pending = None;
        self.info = Info {
            phase,
            reason,
            generation: self.info.generation + 1,
            frame: self.info.frame,
            request: self.info.request,
            direct: self.info.direct,
            ..Default::default()
        };
    }

    /// A new desktop epoch or a pause. Every change drops the old frame and the
    /// secure label; only an available secure epoch sets it again.
    fn desktop(&mut self, d: &DesktopState) {
        if d.available {
            self.clear("waiting", "");
            self.info.secure = d.secure;
        } else {
            self.clear("paused", client::label(d.reason()));
        }
    }

    fn publish(&mut self, frame: Pixels, control: bool) {
        self.info.width = frame.width;
        self.info.height = frame.height;
        self.info.phase = "active";
        self.info.reason = "";
        self.info.can_control = control;
        self.info.frame += 1;
        self.pixels = Some(Arc::new(frame));
    }

    fn accepts(&self, generation: u64) -> bool {
        self.info.generation == generation && self.info.can_control && self.info.phase == "active"
    }
}

struct Input {
    generation: u64,
    event: Option<Event>, // None releases all held input on focus loss.
}

struct Shared {
    state: Mutex<State>,
    input: mpsc::Sender<Input>,
    stop: watch::Sender<bool>,
}

impl Shared {
    fn new() -> (Arc<Self>, mpsc::Receiver<Input>) {
        let (input, rx) = mpsc::channel(256);
        let (stop, _) = watch::channel(false);
        let mut state = State::default();
        state.clear("connecting", "");
        (
            Arc::new(Self {
                state: Mutex::new(state),
                input,
                stop,
            }),
            rx,
        )
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static SESSIONS: LazyLock<Mutex<HashMap<u64, Arc<Shared>>>> = LazyLock::new(Mutex::default);
fn register(s: Arc<Shared>) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, s);
    id
}
fn lookup(id: u64) -> Option<Arc<Shared>> {
    SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
}

/// Starts a controller without blocking the Flutter thread.
/// # Safety
/// origin must point to len readable bytes for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn desk_open(origin: *const u8, len: u32) -> u64 {
    unsafe { open(origin, len, &[]) }
}

/// The same, also trusting clen bytes of PEM: the private CA the user chose for
/// this server (连接设置 in the app). clen 0 is exactly desk_open. A PEM without
/// a certificate fails closed.
/// # Safety
/// origin and ca must point to len and clen readable bytes for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn desk_open_ca(
    origin: *const u8,
    len: u32,
    ca: *const u8,
    clen: u32,
) -> u64 {
    if clen > ca::MAX_LEN as u32 || (clen != 0 && ca.is_null()) {
        return 0;
    }
    let extra = if clen == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(ca, clen as usize) }
    };
    unsafe { open(origin, len, extra) }
}

/// # Safety
/// origin must point to len readable bytes for the duration of this call.
unsafe fn open(origin: *const u8, len: u32, ca: &[u8]) -> u64 {
    if origin.is_null() || !(1..=2048).contains(&len) {
        return 0;
    }
    let data = unsafe { std::slice::from_raw_parts(origin, len as usize) };
    let Ok(url) = std::str::from_utf8(data) else {
        return 0;
    };
    if desk_net::signal::Signal::new(url, None).is_err()
        || (!ca.is_empty() && ca::parse(ca).is_err())
    {
        return 0;
    }
    let (shared, rx) = Shared::new();
    if !client::start(url.to_owned(), ca.to_owned(), shared.clone(), rx) {
        return 0;
    }
    register(shared)
}

/// Describes the certificates in a PEM file, so that the user can compare them
/// with what the server's administrator published before trusting one. Writes
/// UTF-8 JSON: {"certificates":[{"sha256":"AA:BB:…","subject":"CN=…",
/// "issuer":"CN=…","notAfterMs":…}]}.
/// Returns the length; 0 when there is no certificate, -1 when the buffer is
/// too small. A null dst only returns the length.
/// # Safety
/// data must be readable for len bytes and dst writable for capacity bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn desk_ca_info(
    data: *const u8,
    len: u32,
    dst: *mut u8,
    capacity: u32,
) -> i32 {
    if data.is_null() || len == 0 {
        return 0;
    }
    let Ok(info) = ca::describe(unsafe { std::slice::from_raw_parts(data, len as usize) }) else {
        return 0;
    };
    let Ok(json) = serde_json::to_vec(&serde_json::json!({ "certificates": info })) else {
        return 0;
    };
    if dst.is_null() {
        return i32::try_from(json.len()).unwrap_or(-1);
    }
    if json.len() > capacity as usize {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(json.as_ptr(), dst, json.len()) };
    json.len() as i32
}

/// Writes the current metadata as length-delimited UTF-8 JSON. No pixels or credentials.
/// # Safety
/// dst must be writable for capacity bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn desk_poll(id: u64, dst: *mut u8, capacity: u32) -> i32 {
    let Some(s) = lookup(id) else { return 0 };
    let Ok(data) = serde_json::to_vec(&s.lock().info) else {
        return 0;
    };
    if dst.is_null() || data.len() > capacity as usize {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
    data.len() as i32
}

/// Accepts only the current, outstanding issue request. Ownership stays with caller.
/// # Safety
/// data must remain readable for len bytes for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn desk_reply(id: u64, request: u64, data: *const u8, len: u32) -> i32 {
    if data.is_null() || !(1..=65536).contains(&len) {
        return 0;
    }
    let Some(s) = lookup(id) else { return 0 };
    let Ok(reply) =
        serde_json::from_slice(unsafe { std::slice::from_raw_parts(data, len as usize) })
    else {
        return 0;
    };
    let mut state = s.lock();
    if state.info.request != request {
        return 0;
    }
    let Some(tx) = state.pending.take() else {
        return 0;
    };
    state.info.public_key.clear();
    state.info.reconnect_of.clear();
    i32::from(tx.send(reply).is_ok())
}

#[unsafe(no_mangle)]
pub extern "C" fn desk_input(
    id: u64,
    generation: u64,
    kind: u32,
    code: u32,
    x: f64,
    y: f64,
) -> i32 {
    let Some(s) = lookup(id) else { return 0 };
    if !s.lock().accepts(generation) {
        return 0;
    }
    let event = match kind {
        0 => None,
        1 if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => {
            Some(Event::MouseMove(MouseMove {
                x: x as f32,
                y: y as f32,
            }))
        }
        2 | 3 if (1..=3).contains(&code) => Some(Event::MouseButton(MouseButton {
            button: code as i32,
            down: kind == 2,
        })),
        4 if x.abs() <= 100. && y.abs() <= 100. => Some(Event::MouseWheel(MouseWheel {
            dx: x as f32,
            dy: y as f32,
        })),
        7 if code == 0 => Some(Event::RequestSas(true)),
        5 | 6 if (4..=231).contains(&code) => Some(Event::Key(KeyEvent {
            usb_hid_usage: code,
            down: kind == 5,
        })),
        _ => return 0,
    };
    if s.input.try_send(Input { generation, event }).is_err() {
        // Obsolete pointer motion can be dropped. Never silently lose a key release.
        if kind != 1 && kind != 4 {
            s.stop.send_replace(true);
        }
        return 0;
    }
    1
}

/// Returns 1 on copy, 0 for no frame and -1 for query or insufficient storage.
/// # Safety
/// width/height must be distinct writable u32 pointers. Non-null dst must
/// cover capacity bytes and not overlap the outputs. No pointers are retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn desk_frame_copy(
    id: u64,
    dst: *mut u8,
    capacity: u32,
    stride: u32,
    width: *mut u32,
    height: *mut u32,
) -> i32 {
    if width.is_null() || height.is_null() {
        return 0;
    }
    let pixels = lookup(id).and_then(|s| s.lock().pixels.clone());
    let Some(p) = pixels else {
        unsafe {
            *width = 0;
            *height = 0;
        }
        return 0;
    };
    unsafe {
        *width = p.width;
        *height = p.height;
    }
    let row = p.width * 4;
    let needed = u64::from(stride) * u64::from(p.height - 1) + u64::from(row);
    if dst.is_null() || stride < row || needed > u64::from(capacity) {
        return -1;
    }
    for (y, src) in p.bgra.chunks_exact(row as usize).enumerate() {
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), dst.add(y * stride as usize), src.len())
        };
    }
    1
}

/// Request a graceful Bye. The caller can poll for "ended" until desk_close.
#[unsafe(no_mangle)]
pub extern "C" fn desk_stop(id: u64) {
    if let Some(s) = lookup(id) {
        s.stop.send_replace(true);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn desk_close(id: u64) {
    let removed = SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    if let Some(s) = removed {
        s.stop.send_replace(true);
    }
}
