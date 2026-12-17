use desk_net::Desktop;
use desk_proto::v1::{Permission, Reason, SessionEvent, SessionEventAck};
use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

const LIMIT: Duration = Duration::from_secs(120);
// Leave time for scheduling and Stop delivery inside the hard 120 s bound.
// Pausing has a separate deadline, unaffected by this authorization margin.
const AUTH_WINDOW: Duration = LIMIT.saturating_sub(Duration::from_millis(100));

#[derive(PartialEq, Debug)]
pub(crate) enum Change {
    None,
    Pause,
    Resume,
}

pub(crate) struct Gate {
    pub desktop: Desktop,
    pub epoch: u32,
    permission: Permission,
    confirmed: Instant,
    paused: Option<Instant>,
}

impl Gate {
    pub fn new(desktop: Desktop, permission: Permission, confirmed: Instant) -> Self {
        Self {
            desktop,
            permission,
            confirmed,
            paused: None,
            epoch: 1,
        }
    }
    pub fn input(&self, epoch: u32) -> bool {
        self.permission == Permission::Control && self.running() && epoch == self.epoch
    }
    pub fn running(&self) -> bool {
        // 输入和已编码帧可能先于计时器被轮询，使用时也要检查授权。
        self.paused.is_none() && self.check(Instant::now()).is_ok()
    }
    pub fn deadline(&self) -> Instant {
        let authorization = self.confirmed + AUTH_WINDOW;
        self.paused
            .map_or(authorization, |p| authorization.min(p + LIMIT))
    }
    pub fn check(&self, now: Instant) -> Result<(), Reason> {
        if now >= self.confirmed + AUTH_WINDOW {
            return Err(Reason::AuthConfirmTimeout);
        }
        if self.paused.is_some_and(|p| now >= p + LIMIT) {
            return Err(Reason::DesktopUnavailable);
        }
        Ok(())
    }
    pub fn confirm(&mut self, now: Instant) -> Result<(), Reason> {
        self.check(now)?;
        self.confirmed = now;
        Ok(())
    }
    pub fn observe(
        &mut self,
        desktop: Result<Desktop, Reason>,
        now: Instant,
        handover: impl FnOnce(&Desktop, &Desktop) -> bool,
    ) -> Result<Change, Reason> {
        self.check(now)?;
        match desktop {
            Err(Reason::DesktopUnavailable) if self.paused.is_none() => {
                self.paused = Some(now);
                Ok(Change::Pause)
            }
            Err(Reason::DesktopUnavailable) => Ok(Change::None),
            Err(Reason::NoActiveSession) => Err(Reason::LocalSessionChanged),
            Err(reason) => Err(reason),
            Ok(d) if d.session != self.desktop.session || d.worker != self.desktop.worker => {
                // Another desktop can only continue a session that is already paused,
                // and only when the local backend vouches for it (secure desktop design 6.1).
                if !self.paused.is_some_and(|_| handover(&self.desktop, &d)) {
                    return Err(Reason::LocalSessionChanged);
                }
                self.desktop = d;
                self.resume()
            }
            Ok(_) if self.paused.is_some() => self.resume(),
            Ok(_) => Ok(Change::None),
        }
    }

    fn resume(&mut self) -> Result<Change, Reason> {
        self.epoch = self
            .epoch
            .checked_add(1)
            .ok_or(Reason::DesktopUnavailable)?;
        self.paused = None;
        Ok(Change::Resume)
    }
}

// 同一时刻仅发送队头，ACK 依据会话与类型匹配。跨连接保留发生时刻。
#[derive(Default)]
pub(crate) struct Audit {
    queue: VecDeque<SessionEvent>,
    waiting: bool,
}
impl Audit {
    pub fn push(&mut self, event: SessionEvent) {
        self.queue.push_back(event);
    }
    pub fn disconnected(&mut self) {
        self.waiting = false;
    }
    pub fn next(&mut self) -> Option<SessionEvent> {
        if self.waiting {
            return None;
        }
        let head = self.queue.front()?;
        self.waiting = true;
        Some(head.clone())
    }
    pub fn ack(&mut self, a: &SessionEventAck) -> Option<SessionEvent> {
        if self.waiting
            && self
                .queue
                .front()
                .is_some_and(|e| e.session_id == a.session_id && e.r#type == a.r#type)
        {
            if a.reject_reason != 0 {
                eprintln!(
                    "desk-agent: session event rejected type={} reason={}",
                    a.r#type, a.reject_reason
                );
            }
            self.waiting = false;
            return self.queue.pop_front();
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use desk_proto::v1::{SessionEventType, VideoCodec};

    fn desktop() -> Desktop {
        Desktop {
            session: 1,
            worker: 1,
            codec: VideoCodec::Vp9,
            width: 640,
            height: 480,
        }
    }

    #[test]
    fn view_pause_resume_and_replacement() {
        let now = Instant::now();
        let mut g = Gate::new(desktop(), Permission::View, now);
        assert!(!g.input(1));
        let mut control = Gate::new(desktop(), Permission::Control, now);
        assert!(control.input(1));
        assert_eq!(
            control.observe(Err(Reason::DesktopUnavailable), now, |_, _| false),
            Ok(Change::Pause)
        );
        assert!(!control.input(1));
        assert_eq!(
            control.observe(Ok(desktop()), now, |_, _| false),
            Ok(Change::Resume)
        );
        assert!(!control.input(1));
        assert!(control.input(2));
        for d in [
            Desktop {
                session: 2,
                ..desktop()
            },
            Desktop {
                worker: 2,
                ..desktop()
            },
        ] {
            assert_eq!(
                g.observe(Ok(d), now, |_, _| false),
                Err(Reason::LocalSessionChanged)
            );
        }
        assert_eq!(
            g.observe(Err(Reason::PermissionNotGranted), now, |_, _| false),
            Err(Reason::PermissionNotGranted)
        );
    }

    #[test]
    fn only_a_paused_session_moves_to_a_desktop_the_backend_vouches_for() {
        let now = Instant::now();
        let lock = Desktop {
            worker: 7,
            ..desktop()
        };
        let mut g = Gate::new(desktop(), Permission::Control, now);
        // Running: another desktop is always a session change, whoever vouches for it.
        assert_eq!(
            g.observe(Ok(lock), now, |_, _| true),
            Err(Reason::LocalSessionChanged)
        );
        g.observe(Err(Reason::DesktopUnavailable), now, |_, _| false)
            .unwrap();
        assert_eq!(
            g.observe(Ok(lock), now, |_, _| false),
            Err(Reason::LocalSessionChanged)
        );
        assert_eq!(
            g.observe(Ok(lock), now, |previous, next| {
                previous.worker == 1 && next.worker == 7
            }),
            Ok(Change::Resume)
        );
        assert!(g.input(2));
        assert_eq!(g.desktop.worker, 7);
        // Back on the first desktop needs its own voucher and another epoch.
        assert_eq!(
            g.observe(Err(Reason::DesktopUnavailable), now, |_, _| true),
            Ok(Change::Pause)
        );
        assert_eq!(
            g.observe(Ok(desktop()), now, |_, _| false),
            Err(Reason::LocalSessionChanged)
        );
        assert_eq!(
            g.observe(Ok(desktop()), now, |_, _| true),
            Ok(Change::Resume)
        );
        assert!(g.input(3));
    }

    #[tokio::test(start_paused = true)]
    async fn ready_input_cannot_outlive_authorization_between_timer_polls() {
        let gate = Gate::new(desktop(), Permission::Control, Instant::now());
        tokio::time::advance(Duration::from_millis(119_899)).await;
        assert!(gate.input(1));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(!gate.input(1));
        assert!(!gate.running());
        assert_eq!(gate.check(Instant::now()), Err(Reason::AuthConfirmTimeout));
        tokio::time::advance(Duration::from_millis(100)).await;
        assert!(!gate.input(1));
        assert_eq!(gate.check(Instant::now()), Err(Reason::AuthConfirmTimeout));
    }

    #[tokio::test(start_paused = true)]
    async fn independent_authorization_and_lock_deadlines() {
        let start = Instant::now();
        let mut a = Gate::new(desktop(), Permission::Control, start);
        let mut b = Gate::new(desktop(), Permission::Control, start);
        b.observe(Err(Reason::DesktopUnavailable), start, |_, _| false)
            .unwrap();
        tokio::time::advance(Duration::from_secs(119)).await;
        let now = Instant::now();
        a.observe(Err(Reason::DesktopUnavailable), now, |_, _| false)
            .unwrap();
        b.confirm(now).unwrap();
        assert!(a.check(now).is_ok());
        tokio::time::advance(Duration::from_secs(1)).await;
        let now = Instant::now();
        assert_eq!(a.confirm(now), Err(Reason::AuthConfirmTimeout));
        assert_eq!(
            b.observe(Ok(desktop()), now, |_, _| false),
            Err(Reason::DesktopUnavailable)
        );
    }

    #[test]
    fn unconfirmed_events_replayed_in_order_even_after_permanent_rejection() {
        let mut q = Audit::default();
        for ty in [
            SessionEventType::Reserved,
            SessionEventType::Established,
            SessionEventType::Ended,
        ] {
            q.push(SessionEvent {
                session_id: "s".into(),
                r#type: ty as i32,
                at_ms: 100,
                ..Default::default()
            });
        }
        let first = q.next().unwrap();
        assert!(q.next().is_none());
        let mut ack = SessionEventAck {
            session_id: "other".into(),
            r#type: first.r#type,
            reject_reason: 0,
        };
        q.ack(&ack);
        assert!(q.next().is_none());
        q.disconnected();
        assert_eq!(q.next(), Some(first));
        ack.session_id = "s".into();
        q.ack(&ack);
        let second = q.next().unwrap();
        assert_eq!(second.r#type(), SessionEventType::Established);
        ack.r#type = second.r#type;
        ack.reject_reason = 99;
        q.ack(&ack);
        assert_eq!(q.next().unwrap().r#type(), SessionEventType::Ended);
    }

    #[test]
    fn facts_share_the_queue_and_are_confirmed_one_at_a_time() {
        let mut q = Audit::default();
        for (kind, seq, detail) in [
            (SessionEventType::SecureDesktopEntered, 1, "Winlogon"),
            (SessionEventType::Logon, 2, "alice"),
            (SessionEventType::SecureDesktopEntered, 3, "Screen-saver"),
        ] {
            q.push(SessionEvent {
                session_id: "s".into(),
                r#type: kind as i32,
                at_ms: 100,
                seq,
                detail: detail.into(),
                ..Default::default()
            });
        }
        let mut ack = SessionEventAck::default();
        // Only the head is on the wire, and an ack names it by session and type.
        let first = q.next().unwrap();
        assert_eq!((first.seq, first.detail.as_str()), (1, "Winlogon"));
        assert!(q.next().is_none());
        ack.session_id = "s".into();
        ack.r#type = SessionEventType::Logon as i32;
        assert!(q.ack(&ack).is_none(), "not the head");
        assert!(q.next().is_none(), "still waiting for the first one");
        ack.r#type = first.r#type;
        assert!(q.ack(&ack).is_some());
        let second = q.next().unwrap();
        assert_eq!((second.r#type(), second.seq), (SessionEventType::Logon, 2));
        // A repeated confirmation of the first entry cannot take the third one along.
        ack.r#type = first.r#type;
        assert!(q.ack(&ack).is_none(), "another type is not the head");
        ack.r#type = second.r#type;
        assert!(q.ack(&ack).is_some());
        let third = q.next().unwrap();
        assert_eq!(
            (third.r#type(), third.seq, third.detail.as_str()),
            (SessionEventType::SecureDesktopEntered, 3, "Screen-saver")
        );
        // A server that knows no such event rejects it. The queue moves on regardless.
        ack.r#type = third.r#type;
        ack.reject_reason = 1;
        assert!(q.ack(&ack).is_some());
        assert!(q.next().is_none());
    }
}
