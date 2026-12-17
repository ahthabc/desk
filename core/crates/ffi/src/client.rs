//! Async controller. The app handles authenticated HTTPS and token rotation,
//! the controller owns the ephemeral key, WSS and QUIC.
use super::*;
use anyhow::{Context, Result, ensure};
use desk_auth::DeviceKey;
use desk_net::{Network, Offer, quic::Rejected, signal::Signal};
use desk_session::{Controller, Update};
use tokio::{
    runtime::{Builder, Runtime},
    time::{Duration, Instant, interval, timeout},
};

pub(super) static EXECUTOR: LazyLock<Option<Runtime>> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("desk-client")
        .build()
        .ok()
});

pub(super) fn label(reason: Reason) -> &'static str {
    reason
        .as_str_name()
        .strip_prefix("REASON_")
        .unwrap_or("CONNECT_FAILED")
}

fn classify(e: &anyhow::Error) -> Reason {
    e.downcast_ref::<Rejected>()
        .map_or(Reason::ConnectFailed, |r| r.0)
}

/// `ca` is the PEM of the private CA certificates the user chose for this one
/// server. They are trusted on top of the system roots, as for the device service.
fn tls(ca: Option<&[u8]>) -> Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    for cert in ca.map(super::ca::parse).transpose()?.unwrap_or_default() {
        roots.add(cert)?;
    }
    ensure!(!roots.is_empty(), "no system roots");
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Ok(Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

fn signal(origin: &str, ca: Option<&[u8]>) -> Result<Signal> {
    let tls = tls(ca)?;
    Signal::new(origin, Some(tls))
}

async fn issue(
    s: Arc<Shared>,
    original: String,
    public: [u8; 32],
) -> Result<(Network, String, Offer)> {
    let (tx, rx) = oneshot::channel();
    {
        let mut state = s.lock();
        state.info.request += 1;
        state.info.public_key = hex::encode(public);
        state.info.reconnect_of = original;
        state.pending = Some(tx);
    }
    match timeout(Duration::from_secs(30), rx).await?? {
        Reply::Error { error } => {
            let reason =
                Reason::from_str_name(&format!("REASON_{error}")).unwrap_or(Reason::ConnectFailed);
            Err(Rejected(reason).into())
        }
        Reply::Grant {
            session_id,
            device_public_key,
            relay_addr,
            access_token,
            ticket,
        } => {
            ensure!(
                !access_token.is_empty() && session_id.len() == 32,
                "invalid grant"
            );
            let mut device_key = [0; 32];
            hex::decode_to_slice(device_public_key, &mut device_key)?;
            let offer = Offer {
                session_id,
                device_key,
                relay_addr,
                ticket: SignedTicket {
                    ticket: hex::decode(ticket.ticket)?,
                    signature: hex::decode(ticket.signature)?,
                },
            };
            let net = Network::bind("[::]:0".parse()?)
                .or_else(|_| Network::bind("0.0.0.0:0".parse()?))?;
            Ok((net, access_token, offer))
        }
    }
}

/// How far one connection attempt got. A session that never has a channel
/// leaves no other line on the controller. Fixed labels and counts only: the
/// log never holds a ticket, an address or the complete session ID.
struct ConnectTrace {
    log: fn(&str),
    start: Instant,
    sid: Mutex<String>,
    last: Mutex<&'static str>,
}

impl ConnectTrace {
    fn new(log: fn(&str)) -> Self {
        Self {
            log,
            start: Instant::now(),
            sid: Mutex::new("unknown".into()),
            last: Mutex::new("grant"),
        }
    }

    fn session(&self, id: &str) {
        if id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
            *self.sid.lock().unwrap_or_else(|e| e.into_inner()) = id[..8].to_owned();
        }
    }

    fn line(&self, fields: std::fmt::Arguments<'_>) {
        (self.log)(&format!(
            "video sid={} stage=connect_{fields} elapsed_ms={}",
            self.sid.lock().unwrap_or_else(|e| e.into_inner()),
            self.start.elapsed().as_millis()
        ));
    }

    fn step(&self, label: &'static str) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = label;
        self.line(format_args!("{label}"));
    }

    fn failed(&self, reason: Reason) {
        let last = *self.last.lock().unwrap_or_else(|e| e.into_inner());
        self.line(format_args!("failed after={last} reason={}", label(reason)));
    }
}

async fn connect(
    s: Arc<Shared>,
    origin: String,
    ca: Option<Vec<u8>>,
) -> Result<(Controller, Signal)> {
    let trace = ConnectTrace::new(video_log::record);
    let result = async {
        let key = DeviceKey::generate();
        let roots = tokio::task::spawn_blocking(move || signal(&origin, ca.as_deref()));
        let (network, token, offer) = issue(s, String::new(), key.public_key_bytes()).await?;
        trace.session(&offer.session_id);
        let sig = roots.await??;
        let link = network
            .connect(&sig, token, &key, offer, &|label| trace.step(label))
            .await?;
        Ok((Controller::new(link)?, sig))
    }
    .await;
    if let Err(error) = &result {
        trace.failed(classify(error));
    }
    result
}

async fn serve(
    s: &Arc<Shared>,
    controller: &mut Controller,
    rx: &mut mpsc::Receiver<Input>,
    stop: &mut watch::Receiver<bool>,
) -> Result<Reason> {
    {
        let mut state = s.lock();
        state.clear("waiting", "");
        state.info.direct = controller.path() == ConnectionPath::Direct;
    }
    let mut frames = 0u32;
    let mut published = false;
    let mut waiting_since = Instant::now();
    let mut sample = Instant::now();
    let mut ticker = interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => {
                let _ = timeout(Duration::from_secs(1), async {
                    let _ = controller.bye().await;
                    controller.finish_transport().await
                }).await;
                return Ok(Reason::Bye);
            }
            _ = ticker.tick() => {
                let now = Instant::now();
                let mut state=s.lock();
                state.info.rtt_ms=controller.rtt().as_millis() as u32;
                state.info.fps=(frames as f64 / (now-sample).as_secs_f64().max(0.001)).round() as u32;
                frames=0;
                sample=now;
            }
            update = controller.next() => match update? {
                Update::Frame(_, pixels) => {
                    frames+=1;
                    s.lock().publish(pixels,controller.permission()==Permission::Control);
                    if !published {
                        published = true;
                        video_log::record(&format!(
                            "video sid={} epoch={} stage=published elapsed_ms={}",
                            controller.video_label(), controller.epoch(), waiting_since.elapsed().as_millis()
                        ));
                    }
                }
                Update::Desktop(d) => {
                    frames=0;
                    published = false;
                    waiting_since = Instant::now();
                    s.lock().desktop(&d);
                    video_log::record(&format!(
                        "video sid={} epoch={} stage=desktop_{} reason={} secure={}",
                        controller.video_label(), controller.epoch(),
                        if d.available { "resume" } else { "pause" },
                        label(d.reason()), d.available && d.secure
                    ));
                }
                Update::End(reason) => return Ok(reason),
            },
            input = rx.recv() => {
                let input=input.context("closed input")?;
                if !s.lock().accepts(input.generation) {continue}
                let sent = timeout(Duration::from_millis(500), async {
                    match input.event {
                        Some(event) => controller.input(event).await,
                        None => controller.focus_lost().await,
                    }
                }).await;
                if !matches!(sent, Ok(Ok(()))) {
                    return Ok(controller.finish_transport().await);
                }
            }
        }
    }
}

async fn run(
    origin: String,
    ca: Option<Vec<u8>>,
    s: Arc<Shared>,
    mut rx: mpsc::Receiver<Input>,
    mut stop: watch::Receiver<bool>,
) -> Result<Reason> {
    let (mut controller, sig) = tokio::select! {
        biased;
        _ = stop.changed() => return Ok(Reason::Bye),
        result = connect(s.clone(),origin,ca) => result?,
    };
    controller.set_video_logger(video_log::record);
    loop {
        // finish() clears the session ID on a normal end. Keep only the short
        // diagnostic label, independent of the per-epoch first-frame trace.
        let sid = controller.video_label().to_owned();
        let started = Instant::now();
        let result = match serve(&s, &mut controller, &mut rx, &mut stop).await {
            Err(_) if controller.channel_closed() => Ok(controller.finish_transport().await),
            result => result,
        };
        let epoch = controller.epoch();
        video_log::record(&format!(
            "video sid={sid} epoch={epoch} stage=session_end reason={} elapsed_ms={}",
            label(result.as_ref().copied().unwrap_or_else(classify)),
            started.elapsed().as_millis()
        ));
        let reason = result?;
        if reason != Reason::ChannelLost {
            return Ok(reason);
        }
        s.lock().clear("reconnecting", "");
        let reconnect = tokio::select! {
            biased;
            _ = stop.changed() => {
                video_log::record(&format!("video sid={sid} epoch={epoch} stage=reconnect_cancelled"));
                return Ok(Reason::Bye);
            },
            result = controller.reconnect(&sig,|id,public|issue(s.clone(),id,public)) => result,
        };
        match &reconnect {
            Ok(next) => video_log::record(&format!(
                "video sid={sid} epoch={epoch} stage=reconnected next_sid={}",
                next.video_label()
            )),
            Err(error) => video_log::record(&format!(
                "video sid={sid} epoch={epoch} stage=reconnect_failed reason={}",
                label(classify(error))
            )),
        }
        controller = reconnect?;
    }
}

/// `ca` is the PEM of a private CA the user chose for this server, empty for none.
pub(super) fn start(
    origin: String,
    ca: Vec<u8>,
    s: Arc<Shared>,
    rx: mpsc::Receiver<Input>,
) -> bool {
    let Some(runtime) = EXECUTOR.as_ref() else {
        return false;
    };
    let stop = s.stop.subscribe();
    let ca = (!ca.is_empty()).then_some(ca);
    let job = runtime.spawn(run(origin, ca, s.clone(), rx, stop));
    runtime.spawn(async move {
        let reason = match job.await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => classify(&e),
            Err(_) => Reason::ConnectFailed,
        };
        s.lock().clear("ended", label(reason));
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ca::test_support::{ca_params, pem};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};

    thread_local! {
        static LINES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn keep(line: &str) {
        LINES.with_borrow_mut(|lines| lines.push(line.to_owned()));
    }

    /// The lines without their timing, which must be a number at the end.
    fn steps() -> Vec<String> {
        LINES
            .take()
            .into_iter()
            .map(|line| {
                let (step, ms) = line.rsplit_once(" elapsed_ms=").unwrap();
                ms.parse::<u64>().unwrap();
                step.to_owned()
            })
            .collect()
    }

    #[test]
    fn a_connection_attempt_records_each_step_and_where_it_failed() {
        let trace = ConnectTrace::new(keep);
        trace.session("4d07451d0000000000000000000000ff");
        trace.step("requested");
        trace.step("relay_requested");
        trace.failed(Reason::ConnectFailed);
        assert_eq!(
            steps(),
            [
                "video sid=4d07451d stage=connect_requested",
                "video sid=4d07451d stage=connect_relay_requested",
                "video sid=4d07451d stage=connect_failed after=relay_requested reason=CONNECT_FAILED",
            ]
        );

        // No grant, so no session yet. An id that is not one is never printed.
        let trace = ConnectTrace::new(keep);
        trace.failed(Reason::NotAuthorized);
        trace.session("unsafe\nvalue");
        trace.step("requested");
        assert_eq!(
            steps(),
            [
                "video sid=unknown stage=connect_failed after=grant reason=NOT_AUTHORIZED",
                "video sid=unknown stage=connect_requested",
            ]
        );
    }

    struct Fixture {
        ca_pem: Vec<u8>,
        other_pem: Vec<u8>,
        cert: rustls::pki_types::CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    }

    /// A server certificate for 127.0.0.1 issued by one private CA, and a second
    /// private CA that never signed anything.
    fn fixture() -> Fixture {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let ca = ca_params().self_signed(&ca_key).unwrap();
        let issuer = rcgen::Issuer::new(ca_params(), ca_key);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let other = ca_params()
            .self_signed(&rcgen::KeyPair::generate().unwrap())
            .unwrap();
        Fixture {
            ca_pem: pem(ca.der()),
            other_pem: pem(other.der()),
            cert: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        }
    }

    /// Serves until aborted. In TLS 1.3 a server cannot tell a client that
    /// rejected its certificate from one that did not, so every connection
    /// counts the same here and the client decides.
    async fn serve(
        cert: rustls::pki_types::CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
            while let Ok((stream, _)) = listener.accept().await {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    acceptor.accept(stream),
                )
                .await;
            }
        });
        (port, task)
    }

    async fn shake(port: u16, ca: Option<&[u8]>) -> Result<()> {
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        let name = ServerName::try_from("127.0.0.1")?;
        tokio_rustls::TlsConnector::from(tls(ca)?)
            .connect(name, stream)
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_private_ca_is_trusted_only_when_the_user_chose_it() {
        let f = fixture();
        let (port, task) = serve(f.cert.clone(), f.key.clone_key()).await;
        // The system roots alone do not know the CA, nor does another private CA,
        // and a file without a certificate is refused before any connection.
        assert!(shake(port, None).await.is_err());
        assert!(shake(port, Some(&f.other_pem)).await.is_err());
        assert!(tls(Some(b"not a certificate")).is_err());
        assert!(shake(port, Some(&[])).await.is_err());
        shake(port, Some(&f.ca_pem)).await.unwrap();
        task.abort();
    }
}
