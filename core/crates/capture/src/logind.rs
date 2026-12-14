//! No shelling out or parsing human-readable loginctl output. Use logind's
//! seat/session records plus a fresh LockedHint property for every check.
use super::*;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::null_mut;

type Str = *const c_char;
type Out = *mut *mut c_char;
type Bus = *mut c_void;

#[link(name = "libsystemd.so.0", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn sd_seat_get_active(seat: Str, session: Out, uid: *mut u32) -> i32;
    fn sd_pid_get_session(pid: i32, session: Out) -> i32;
    fn sd_pid_get_owner_uid(pid: i32, uid: *mut u32) -> i32;
    fn sd_session_is_active(session: Str) -> i32;
    fn sd_session_is_remote(session: Str) -> i32;
    fn sd_session_get_class(session: Str, class: Out) -> i32;
    fn sd_session_get_type(session: Str, kind: Out) -> i32;
    fn sd_session_get_desktop(session: Str, desktop: Out) -> i32;
    fn sd_session_get_display(session: Str, display: Out) -> i32;
    fn sd_bus_open_system(bus: *mut Bus) -> i32;
    fn sd_bus_set_method_call_timeout(bus: Bus, usec: u64) -> i32;
    fn sd_bus_path_encode(prefix: Str, external: Str, out: Out) -> i32;
    fn sd_bus_get_property_trivial(
        bus: Bus,
        dest: Str,
        path: Str,
        interface: Str,
        member: Str,
        error: *mut c_void,
        kind: c_char,
        result: *mut c_void,
    ) -> i32;
    fn sd_bus_unref(bus: Bus) -> Bus;
}

// The sd-login string functions return malloc-allocated, NUL-terminated data.
fn string(call: impl FnOnce(Out) -> i32) -> Option<CString> {
    let mut ptr = null_mut();
    if call(&mut ptr) < 0 || ptr.is_null() {
        return None;
    }
    unsafe {
        let s = CStr::from_ptr(ptr).to_owned();
        libc::free(ptr.cast());
        Some(s)
    }
}

fn locked(session: &CStr) -> Option<bool> {
    unsafe {
        let path = string(|out| {
            sd_bus_path_encode(
                c"/org/freedesktop/login1/session".as_ptr(),
                session.as_ptr(),
                out,
            )
        })?;
        let mut bus = null_mut();
        if sd_bus_open_system(&mut bus) < 0 {
            return None;
        }
        let mut value = -1i32;
        let ok = sd_bus_set_method_call_timeout(bus, 250_000) >= 0
            && sd_bus_get_property_trivial(
                bus,
                c"org.freedesktop.login1".as_ptr(),
                path.as_ptr(),
                c"org.freedesktop.login1.Session".as_ptr(),
                c"LockedHint".as_ptr(),
                null_mut(),
                b'b' as c_char,
                (&raw mut value).cast(),
            ) >= 0;
        sd_bus_unref(bus);
        match (ok, value) {
            (true, 0) => Some(false),
            (true, 1) => Some(true),
            _ => None,
        }
    }
}

fn local(pid: i32, uid: u32) -> Option<(u64, CString)> {
    let mut active_uid = 0;
    unsafe {
        let id = string(|out| sd_seat_get_active(c"seat0".as_ptr(), out, &mut active_uid))?;
        if active_uid != uid
            || sd_session_is_active(id.as_ptr()) <= 0
            || sd_session_is_remote(id.as_ptr()) != 0
            || string(|out| sd_session_get_class(id.as_ptr(), out))?.to_bytes() != b"user"
        {
            return None;
        }
        if let Some(peer) = string(|out| sd_pid_get_session(pid, out)) {
            if peer != id {
                return None;
            }
        } else {
            // systemd --user services live in user@UID.service, outside session
            // scopes. Require logind ownership of that per-user service too.
            let mut owner = 0;
            if sd_pid_get_owner_uid(pid, &mut owner) < 0 || owner != uid {
                return None;
            }
        }
        let text = id.to_str().ok()?;
        let session = if let Some(n) = text.strip_prefix('c') {
            u64::from(n.parse::<u32>().ok()?) | (1 << 32)
        } else {
            u64::from(text.parse::<u32>().ok()?)
        };
        Some((session, id))
    }
}

pub fn peer_session(pid: u32, uid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    Some(local(pid.try_into().ok()?, uid)?.0)
}
pub fn session_id() -> Option<u64> {
    Some(local(0, unsafe { libc::geteuid() })?.0)
}

pub(crate) fn check(scope: Scope, _prompt: bool) -> (Option<u64>, AgentStatus) {
    if scope == Scope::Secure {
        return (None, unsupported());
    }
    let Some((number, id)) = local(0, unsafe { libc::geteuid() }) else {
        return (None, guard::probe(None, None, None));
    };
    let session = Some(number);
    let (kind, desktop, display) = unsafe {
        (
            string(|out| sd_session_get_type(id.as_ptr(), out)).unwrap_or_default(),
            string(|out| sd_session_get_desktop(id.as_ptr(), out)).unwrap_or_default(),
            string(|out| sd_session_get_display(id.as_ptr(), out)).unwrap_or_default(),
        )
    };
    let current = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let desktop = if current.is_empty() {
        desktop.to_string_lossy().into_owned()
    } else {
        current
    };
    if !environment::supported(
        &kind.to_string_lossy(),
        &desktop,
        &display.to_string_lossy(),
        &std::env::var("DISPLAY").unwrap_or_default(),
    ) {
        return (session, unsupported());
    }
    (session, guard::probe(session, locked(&id), None))
}
