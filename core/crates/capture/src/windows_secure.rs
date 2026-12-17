//! The secure worker follows the console's input desktop on its one thread. It never
//! attaches to `Default`: that desktop belongs to the login worker. Secure desktop
//! design 3.4. No window is created and no hook installed, so the same thread can
//! attach to the next secure desktop.
use super::*;
use desk_proto::v1::Reason;
use std::{
    cell::RefCell,
    hash::{DefaultHasher, Hash, Hasher},
    sync::atomic::{AtomicU64, Ordering},
};

thread_local! {
    /// The desktop this thread is attached to, and a stamp unique to that attachment.
    static ATTACHED: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
}
static ATTACHMENTS: AtomicU64 = AtomicU64::new(0);

/// SetThreadDesktop, and what capture and input need on that desktop.
const ACCESS: u32 = DESKTOP_READOBJECTS.0
    | DESKTOP_WRITEOBJECTS.0
    | DESKTOP_SWITCHDESKTOP.0
    | DESKTOP_JOURNALPLAYBACK.0
    | DESKTOP_CREATEWINDOW.0;

fn thread_desktop() -> Option<String> {
    // The handle belongs to the thread and is never closed here.
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok()?;
    desktop_name(desktop)
}

/// The name of the secure desktop this thread is attached to, for the service's audit
/// of a session that enters it (secure desktop design 7). `Winlogon` unless another
/// desktop, a screen saver for example, receives input.
pub fn attached_secure() -> Option<String> {
    ATTACHED.with(|attached| attached.borrow().as_ref().map(|(name, _)| name.clone()))
}

fn input_desktop() -> Option<String> {
    // Only the name is read. The input desktop is never switched or written to here.
    let desktop =
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) }.ok()?;
    let name = desktop_name(desktop);
    unsafe {
        let _ = CloseDesktop(desktop);
    }
    name
}

/// Record the thread's desktop. Input and frames are bound to the stamp of this attachment.
fn remember() {
    let Some(name) = thread_desktop() else {
        return;
    };
    let mut hash = DefaultHasher::new();
    (
        "secure-desktop",
        ATTACHMENTS.fetch_add(1, Ordering::Relaxed),
        &name,
    )
        .hash(&mut hash);
    ATTACHED.with(|attached| *attached.borrow_mut() = Some((name, hash.finish())));
}

/// Compare the calling thread's desktop with the one that receives input.
pub fn follow_secure() -> windows_session::Follow {
    let step = windows_session::follow(input_desktop().as_deref(), thread_desktop().as_deref());
    // The worker process starts on `Winlogon`, before anything was attached.
    if step == windows_session::Follow::Stay
        && ATTACHED.with(|attached| attached.borrow().is_none())
    {
        remember();
    }
    step
}

/// Attach the calling thread to a secure desktop by name.
pub fn attach_secure(name: &str) -> Result<()> {
    if thread_desktop().is_none_or(|current| !current.eq_ignore_ascii_case(name)) {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let desktop = unsafe {
            OpenDesktopW(
                PCWSTR(wide.as_ptr()),
                DESKTOP_CONTROL_FLAGS(0),
                false,
                ACCESS,
            )?
        };
        let result = unsafe { SetThreadDesktop(desktop) };
        unsafe {
            let _ = CloseDesktop(desktop);
        }
        result?;
    }
    remember();
    Ok(())
}

/// WTS logon times are FILETIMEs. The service compares them with the moment a remote
/// session reserved the console (design 4.4).
pub fn filetime() -> i64 {
    let now = unsafe { GetSystemTimeAsFileTime() };
    ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64
}

pub(super) fn check() -> (Option<u64>, AgentStatus) {
    // Available only on the secure desktop this thread attached to, and only while
    // that desktop still receives input. Anything else, `Default` included, is closed.
    let attached = ATTACHED.with(|attached| attached.borrow().clone());
    let id = attached
        .filter(|(name, _)| input_desktop().is_some_and(|input| input.eq_ignore_ascii_case(name)))
        .map(|(_, stamp)| stamp);
    (
        id,
        AgentStatus {
            desktop_available: id.is_some(),
            unavailable_reason: if id.is_some() {
                Reason::Unspecified
            } else {
                Reason::DesktopUnavailable
            } as i32,
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_process_never_has_a_secure_desktop() {
        // The tests run as the signed-in user, without any attachment.
        assert_ne!(follow_secure(), windows_session::Follow::Stay);
        assert_eq!(check().0, None);
        assert!(!check().1.desktop_available);
        assert_eq!(check().1.unavailable_reason(), Reason::DesktopUnavailable);
        assert!(crate::active_session(Scope::Secure).is_err());
    }
}
