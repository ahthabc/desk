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

fn label(reason: Reason) -> &'static str {
    reason
        .as_str_name()
        .strip_prefix("REASON_")
        .unwrap_or("CONNECT_FAILED")
}

fn classify(e: &anyhow::Error) -> Reason {
    e.downcast_ref::<Rejected>()
        .map_or(Reason::ConnectFailed, |r| r.0)
}

fn signal(origin: &str) -> Result<Signal> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    ensure!(!roots.is_empty(), "no system roots");
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Signal::new(origin, Some(Arc::new(tls)))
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

async fn connect(s: Arc<Shared>, origin: String) -> Result<(Controller, Signal)> {
    let key = DeviceKey::generate();
    let roots = tokio::task::spawn_blocking(move || signal(&origin));
    let (network, token, offer) = issue(s, String::new(), key.public_key_bytes()).await?;
    let sig = roots.await??;
    let link = network.connect(&sig, token, &key, offer).await?;
    Ok((Controller::new(link)?, sig))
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
                }
                Update::Desktop(d) => {
                    frames=0;
                    if d.available {
                        s.lock().clear("waiting","");
                    } else {
                        s.lock().clear("paused",label(d.reason()));
                    }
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
    s: Arc<Shared>,
    mut rx: mpsc::Receiver<Input>,
    mut stop: watch::Receiver<bool>,
) -> Result<Reason> {
    let (mut controller, sig) = tokio::select! {
        biased;
        _ = stop.changed() => return Ok(Reason::Bye),
        result = connect(s.clone(),origin) => result?,
    };
    loop {
        let reason = match serve(&s, &mut controller, &mut rx, &mut stop).await {
            Ok(reason) => reason,
            Err(_) if controller.channel_closed() => controller.finish_transport().await,
            Err(error) => return Err(error),
        };
        if reason != Reason::ChannelLost {
            return Ok(reason);
        }
        s.lock().clear("reconnecting", "");
        controller = tokio::select! {
            biased;
            _ = stop.changed() => return Ok(Reason::Bye),
            result = controller.reconnect(&sig,|id,public|issue(s.clone(),id,public)) => result?,
        };
    }
}

pub(super) fn start(origin: String, s: Arc<Shared>, rx: mpsc::Receiver<Input>) -> bool {
    let Some(runtime) = EXECUTOR.as_ref() else {
        return false;
    };
    let stop = s.stop.subscribe();
    let job = runtime.spawn(run(origin, s.clone(), rx, stop));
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
