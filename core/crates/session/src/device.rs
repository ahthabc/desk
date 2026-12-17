//! 长期设备信令。媒体任务独立维护授权截止时间，网络重试不能延长租期。
use crate::{
    Backend, Fact,
    state::{Audit, Gate},
    stream,
};
use anyhow::{Context, Result};
use desk_net::{
    Device, HandshakeNotice,
    quic::Rejected,
    signal::{DeviceRejected, Signal, Wire},
};
use desk_proto::{
    prost::Message,
    v1::{signal_message::Body, *},
};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, sleep},
};

struct Active {
    id: String,
    lease: watch::Sender<Result<Instant, Reason>>,
    start: Instant,
    at_ms: i64,
    /// The number of the last fact reported, see `SessionEvent::seq`.
    seq: u32,
}

impl Active {
    fn stop(&self, reason: Reason) {
        self.lease.send_if_modified(|old| {
            if old.is_err() {
                return false;
            }
            *old = Err(reason);
            true
        });
    }
    fn verdict(&self, v: Verdict) {
        if self.id != v.session_id {
            return;
        }
        if v.proceed && v.reason == 0 {
            self.lease.send_if_modified(|old| {
                if old.is_err() {
                    return false;
                }
                *old = Ok(Instant::now());
                true
            });
        } else {
            self.stop(if v.reason == 0 {
                Reason::NotAuthorized
            } else {
                v.reason()
            });
        }
    }
    fn event(
        &self,
        ty: SessionEventType,
        path: ConnectionPath,
        reason: Reason,
        when: Instant,
    ) -> SessionEvent {
        SessionEvent {
            session_id: self.id.clone(),
            r#type: ty as i32,
            path: path as i32,
            reason: reason as i32,
            at_ms: self
                .at_ms
                .saturating_add(when.saturating_duration_since(self.start).as_millis() as i64),
            ..Default::default()
        }
    }
    /// A fact the backend observed is the next numbered event of this session (design 7).
    fn fact(&self, fact: Fact, seq: u32) -> SessionEvent {
        SessionEvent {
            session_id: self.id.clone(),
            r#type: fact.kind as i32,
            at_ms: self
                .at_ms
                .saturating_add(fact.at.saturating_duration_since(self.start).as_millis() as i64),
            seq,
            detail: fact.detail,
            ..Default::default()
        }
    }
}

fn report(active: Option<&Active>) -> SessionReport {
    SessionReport {
        sessions: active
            .into_iter()
            .map(|s| ReportedSession {
                session_id: s.id.clone(),
                state: ReportedState::Established as i32,
            })
            .collect(),
    }
}

fn session_id(req: &ConnectRequest) -> Result<String> {
    Ok(SessionTicket::decode(
        req.ticket
            .as_ref()
            .context("missing ticket")?
            .ticket
            .as_slice(),
    )?
    .session_id)
}

struct Runtime<B> {
    device: Device,
    backend: Arc<B>,
    audit: Audit,
    active: Option<Active>,
    media: JoinSet<(Reason, Instant)>,
}

impl<B: Backend + 'static> Runtime<B> {
    async fn connect(
        &mut self,
        wire: &mut Wire,
        req: ConnectRequest,
        server: i64,
        reports: &mut tokio::time::Interval,
    ) -> Result<()> {
        let id = session_id(&req)?;
        if self.active.is_some() {
            if self.active.as_ref().is_some_and(|s| s.id != id) {
                self.audit
                    .push(failed(id.clone(), server, Reason::DeviceBusy));
            }
            wire.send(Body::ConnectResponse(ConnectResponse {
                session_id: id.clone(),
                reason: Reason::DeviceBusy as i32,
                ..Default::default()
            }))
            .await?;
            return Ok(());
        }
        let received = Instant::now();
        let initial = match self.device.verified_target(&req) {
            Ok(target) => {
                // The signed permission reaches the local backend before it reserves anything.
                self.backend.verified_grant(&target);
                self.backend.initial_desktop(&target.desktop_id).await
            }
            Err(reason) => Err(reason),
        };
        self.backend.noted(match &initial {
            Ok(_) => format!(
                "session {}: desktop reserved after {} ms",
                short(&id),
                received.elapsed().as_millis()
            ),
            Err(reason) => format!(
                "session {}: no desktop for the reservation, {} ms: {reason:?}",
                short(&id),
                received.elapsed().as_millis()
            ),
        });
        let desktop = || match (initial, self.backend.desktop()) {
            (Err(e), _) => Err(e),
            (Ok(a), Ok(b)) if a.worker != b.worker || a.session != b.session => {
                Err(Reason::LocalSessionChanged)
            }
            (Ok(a), Err(Reason::DesktopUnavailable))
                if self.backend.instance() != Some((a.session, a.worker)) =>
            {
                Err(Reason::LocalSessionChanged)
            }
            (_, d) => d,
        };
        let start = Instant::now();
        let mut at_ms = server.saturating_add(start.duration_since(received).as_millis() as i64);
        let mut confirmed = start;
        let result = self
            .device
            .accept_notified(
                wire,
                req,
                desktop,
                |addr| self.backend.advertise(addr),
                Some(reports),
                |notice| {
                    match notice {
                        HandshakeNotice::Event(event) => {
                            if event.r#type() == SessionEventType::Reserved {
                                at_ms = event.at_ms;
                            }
                            self.audit.push(event);
                        }
                        HandshakeNotice::Ack(ack) => {
                            if let Some(event) = self.audit.ack(&ack) {
                                self.backend.acknowledged(&event, ack.reject_reason);
                            }
                        }
                        HandshakeNotice::Confirmed(when) => confirmed = when,
                    }
                    self.audit.next()
                },
            )
            .await;
        let (link, username) = match result {
            Ok(link) => link,
            Err(e) => {
                let reason = e
                    .downcast_ref::<Rejected>()
                    .map_or(Reason::ConnectFailed, |r| r.0);
                self.backend.noted(format!(
                    "session {}: no channel to the controller, {} ms after its reservation: {reason:?}",
                    short(&id),
                    received.elapsed().as_millis()
                ));
                self.audit.push(failed(
                    id,
                    at_ms.saturating_add(start.duration_since(received).as_millis() as i64),
                    reason,
                ));
                return Ok(());
            }
        };
        self.backend.noted(format!(
            "session {}: channel to the controller {:?}, {} ms after its reservation",
            short(&id),
            link.path,
            received.elapsed().as_millis()
        ));
        let (lease, rx) = watch::channel(Ok(confirmed));
        let live = Active {
            id,
            lease,
            start,
            at_ms,
            seq: 0,
        };
        self.audit.push(live.event(
            SessionEventType::Established,
            link.path,
            Reason::Unspecified,
            Instant::now(),
        ));
        let backend = self.backend.clone();
        let gate = Gate::new(
            desk_net::Desktop {
                width: link.channel.ack.width,
                height: link.channel.ack.height,
                ..initial.map_err(|_| anyhow::anyhow!("missing reserved desktop"))?
            },
            link.channel.ack.permission(),
            confirmed,
        );
        self.media
            .spawn(stream::serve(link, username, backend, gate, rx));
        self.active = Some(live);
        Ok(())
    }

    /// The facts the backend raised reach the audit queue before the event that ends
    /// their session (design 7).
    fn drain(&mut self) {
        collect(self.active.as_mut(), self.backend.facts(), &mut self.audit);
    }

    fn finish(&mut self, ended: Option<Result<(Reason, Instant), tokio::task::JoinError>>) {
        self.drain();
        if let Some(live) = self.active.take() {
            let (reason, when) = ended
                .and_then(Result::ok)
                .unwrap_or((Reason::LocalSessionChanged, Instant::now()));
            self.backend.noted(format!(
                "session {}: ended after {} ms: {reason:?}",
                short(&live.id),
                live.start.elapsed().as_millis()
            ));
            self.device.end(reason);
            self.audit.push(live.event(
                SessionEventType::Ended,
                ConnectionPath::Unspecified,
                reason,
                when,
            ));
        }
    }

    async fn online(&mut self, mut wire: Wire, auth: AuthOk) -> Result<()> {
        let clock = Instant::now();
        self.backend.signal(Some(auth.device_state()));
        let mut status = interval(Duration::from_secs(1));
        let mut reports = interval(Duration::from_secs(30));
        reports.set_missed_tick_behavior(MissedTickBehavior::Skip);
        reports.tick().await;
        let mut previous = None;
        loop {
            self.drain();
            if let Some(event) = self.audit.next() {
                wire.send(Body::SessionEvent(event)).await?;
            }
            tokio::select! {
                biased;
                ended = self.media.join_next(), if !self.media.is_empty() => self.finish(ended),
                _ = reports.tick() => {
                    if self.active.is_some() {
                        wire.send(Body::SessionReport(report(self.active.as_ref())))
                            .await?;
                    }
                }
                _ = status.tick() => {
                    let now = self.backend.status();
                    if previous.as_ref() != Some(&now) {
                        previous = Some(now.clone());
                        wire.send(Body::AgentStatus(now)).await?;
                    }
                }
                msg = wire.recv() => match msg? {
                    Body::SessionEventAck(ack) => {
                        if let Some(event) = self.audit.ack(&ack) {
                            self.backend.acknowledged(&event, ack.reject_reason);
                        }
                    }
                    Body::SessionVerdict(answer) => {
                        if let Some(active) = &self.active {
                            for v in answer.verdicts {
                                active.verdict(v);
                            }
                        }
                    }
                    Body::Revoke(r) => {
                        if let Some(live) = &self.active {
                            if r.session_id == live.id {
                                live.stop(Reason::Revoked);
                            }
                        }
                    }
                    Body::DeviceApproved(_) => self.backend.signal(Some(DeviceState::Active)),
                    Body::LogRequest(req) => {
                        wire.send(Body::LogResponse(log_reply(&*self.backend, req)))
                            .await?;
                    }
                    Body::ConnectRequest(req) => {
                        let now = auth
                            .server_time_ms
                            .saturating_add(clock.elapsed().as_millis() as i64);
                        self.connect(&mut wire, req, now, &mut reports).await?;
                    }
                    _ => {}
                },
            }
        }
    }
}
/// The server relays the answer to whoever asked and keeps none of it.
fn log_reply(backend: &impl Backend, req: LogRequest) -> LogResponse {
    LogResponse {
        request_id: req.request_id,
        lines: backend.log(),
    }
}

fn failed(id: String, at_ms: i64, reason: Reason) -> SessionEvent {
    SessionEvent {
        session_id: id,
        at_ms,
        r#type: SessionEventType::Failed as i32,
        reason: reason as i32,
        ..Default::default()
    }
}

/// The first characters of a session's id: enough to find it in the server's records.
fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// The facts a backend raised become the session's next numbered events, in the order
/// they happened. Without a running session there is nothing to report them for.
fn collect(live: Option<&mut Active>, facts: impl IntoIterator<Item = Fact>, audit: &mut Audit) {
    let Some(live) = live else {
        return;
    };
    for fact in facts {
        match live.seq.checked_add(1) {
            Some(seq) => {
                live.seq = seq;
                audit.push(live.fact(fact, seq));
            }
            None => break,
        }
    }
}

/// 持有设备的长期 UDP 端口与内存重发队列。设备被删除后通知本地后端并返回。
pub async fn run_device(
    device: Device,
    signal: Signal,
    id: String,
    backend: impl Backend + 'static,
) -> Result<()> {
    let mut rt = Runtime {
        device,
        backend: Arc::new(backend),
        audit: Audit::default(),
        active: None,
        media: JoinSet::new(),
    };
    let mut delay = 1;
    loop {
        if let Some(ended) = rt.media.try_join_next() {
            rt.finish(Some(ended));
        }
        match rt
            .device
            .authenticate(&signal, &id, report(rt.active.as_ref()))
            .await
        {
            Ok((wire, auth)) => {
                delay = 1;
                let _ = rt.online(wire, auth).await;
                rt.audit.disconnected();
                rt.backend.signal(None);
            }
            Err(e) => {
                if let Some(DeviceRejected(reason)) = e.downcast_ref() {
                    if let Some(live) = &rt.active {
                        live.stop(Reason::Revoked);
                        let ended = rt.media.join_next().await;
                        rt.finish(ended);
                    }
                    rt.backend.signal(None);
                    rt.backend.rejected(*reason);
                    if *reason == AuthRejectReason::UnknownDevice {
                        rt.backend.deleted();
                        return Ok(());
                    }
                }
            }
        }
        let reconnect = sleep(Duration::from_secs(delay));
        tokio::pin!(reconnect);
        tokio::select! {
            ended = rt.media.join_next(), if !rt.media.is_empty() => {
                rt.finish(ended);
                reconnect.await;
            }
            _ = &mut reconnect => {}
        }
        delay = (delay * 2).min(60);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn reconnection_does_not_renew_lease_or_revive_a_revoked_session() {
        let start = Instant::now();
        let (lease, rx) = watch::channel(Ok(start));
        let live = Active {
            id: "s".into(),
            start,
            at_ms: 2000,
            seq: 0,
            lease,
        };
        tokio::time::advance(Duration::from_secs(100)).await;
        assert_eq!(report(Some(&live)).sessions[0].session_id, "s");
        live.verdict(Verdict {
            session_id: "stale".into(),
            proceed: true,
            reason: 0,
        });
        assert_eq!(*rx.borrow(), Ok(start));
        assert_eq!(
            live.event(
                SessionEventType::Ended,
                ConnectionPath::Direct,
                Reason::Bye,
                Instant::now()
            )
            .at_ms,
            102000
        );
        live.verdict(Verdict {
            session_id: "s".into(),
            proceed: true,
            reason: 0,
        });
        assert_eq!(*rx.borrow(), Ok(Instant::now()));
        live.stop(Reason::Revoked);
        live.verdict(Verdict {
            session_id: "s".into(),
            proceed: true,
            reason: 0,
        });
        assert_eq!(*rx.borrow(), Err(Reason::Revoked));
    }

    #[tokio::test(start_paused = true)]
    async fn facts_are_numbered_and_ahead_of_the_event_that_ends_their_session() {
        let start = Instant::now();
        let (lease, _rx) = watch::channel(Ok(start));
        let mut live = Active {
            id: "s".into(),
            start,
            at_ms: 2000,
            seq: 0,
            lease,
        };
        let mut audit = Audit::default();
        let fact = |kind: SessionEventType, detail: &str| Fact {
            kind,
            detail: detail.into(),
            at: Instant::now(),
        };
        // No session runs: a fact is not kept for a later one.
        collect(None, [fact(SessionEventType::Logon, "nobody")], &mut audit);
        assert!(audit.next().is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
        collect(
            Some(&mut live),
            [
                fact(SessionEventType::SecureDesktopEntered, "Winlogon"),
                fact(SessionEventType::Logon, "alice"),
            ],
            &mut audit,
        );
        // The session ends a while after the facts happened.
        tokio::time::advance(Duration::from_secs(1)).await;
        audit.push(live.event(
            SessionEventType::Ended,
            ConnectionPath::Unspecified,
            Reason::Bye,
            Instant::now(),
        ));
        let mut ack = SessionEventAck {
            session_id: "s".into(),
            ..Default::default()
        };
        let first = audit.next().unwrap();
        assert_eq!(
            (
                first.r#type(),
                first.seq,
                first.at_ms,
                first.detail.as_str()
            ),
            (SessionEventType::SecureDesktopEntered, 1, 3000, "Winlogon")
        );
        ack.r#type = first.r#type;
        assert!(audit.ack(&ack).is_some());
        let second = audit.next().unwrap();
        assert_eq!(
            (
                second.r#type(),
                second.seq,
                second.at_ms,
                second.detail.as_str()
            ),
            (SessionEventType::Logon, 2, 3000, "alice")
        );
        ack.r#type = second.r#type;
        assert!(audit.ack(&ack).is_some());
        let ended = audit.next().unwrap();
        assert_eq!(
            (ended.r#type(), ended.seq, ended.at_ms),
            (SessionEventType::Ended, 0, 4000),
            "lifecycle events stay unnumbered and come last"
        );
    }
}

#[cfg(test)]
mod noted {
    use super::*;

    #[test]
    fn a_log_request_is_answered_with_the_backends_notes_under_its_number() {
        struct Notes;
        impl Backend for Notes {
            fn status(&self) -> AgentStatus {
                AgentStatus::default()
            }
            fn desktop(&self) -> Result<desk_net::Desktop, Reason> {
                Err(Reason::NoActiveSession)
            }
            fn command(&self, _: crate::Command) -> Result<()> {
                Ok(())
            }
            fn subscribe(&self) -> tokio::sync::mpsc::Receiver<(u32, desk_codec::Encoded)> {
                tokio::sync::mpsc::channel(1).1
            }
            fn log(&self) -> Vec<String> {
                vec!["first".into(), "second".into()]
            }
        }
        let reply = log_reply(&Notes, LogRequest { request_id: 41 });
        assert_eq!(reply.request_id, 41);
        assert_eq!(reply.lines, ["first", "second"]);
    }

    #[test]
    fn a_session_is_named_by_the_first_characters_of_its_id_whatever_they_are() {
        assert_eq!(short("1a2b3c4d-5e6f-4a7b"), "1a2b3c4d");
        assert_eq!(short("1a2b"), "1a2b");
        assert_eq!(short("会话"), "会话");
        assert_eq!(short(""), "");
    }
}
