//! 长期设备信令。媒体任务独立维护授权截止时间，网络重试不能延长租期。
use crate::{
    Backend,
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
        let (initial, secure) = match self.device.verified_target(&req) {
            Ok((target, secure)) => match self.backend.initial_desktop(&target).await {
                Err(Reason::DesktopUnavailable) if secure => (self.backend.lock_screen(), true),
                initial => (initial, secure),
            },
            Err(reason) => (Err(reason), false),
        };
        let desktop = || match (
            initial,
            crate::current(&*self.backend, secure).map(|(d, _)| d),
        ) {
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
                self.audit.push(failed(
                    id,
                    at_ms.saturating_add(start.elapsed().as_millis() as i64),
                    reason,
                ));
                return Ok(());
            }
        };
        let (lease, rx) = watch::channel(Ok(confirmed));
        let live = Active {
            id,
            lease,
            start,
            at_ms,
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
        )
        .with_secure(secure);
        self.media
            .spawn(stream::serve(link, username, backend, gate, rx));
        self.active = Some(live);
        Ok(())
    }

    fn finish(&mut self, ended: Option<Result<(Reason, Instant), tokio::task::JoinError>>) {
        if let Some(live) = self.active.take() {
            let (reason, when) = ended
                .and_then(Result::ok)
                .unwrap_or((Reason::LocalSessionChanged, Instant::now()));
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
fn failed(id: String, at_ms: i64, reason: Reason) -> SessionEvent {
    SessionEvent {
        session_id: id,
        at_ms,
        r#type: SessionEventType::Failed as i32,
        reason: reason as i32,
        ..Default::default()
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
}
