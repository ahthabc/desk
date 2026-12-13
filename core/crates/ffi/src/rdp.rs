//! Interactive direct RDP, using the same texture and focus lifecycle as Desk.
//! No remote metadata chooses a destination. No fallback from NLA to TLS-only.
use super::*;
use ironrdp::{
    connector::{
        self, ConnectorErrorKind, Credentials, DesktopSize,
        connection_activation::{ConnectionActivationFactory, ConnectionActivationState},
    },
    graphics::image_processing::PixelFormat,
    input::{Database, MouseButton, MousePosition, Operation, Scancode},
    pdu::{gcc::KeyboardType, nego::NegoRequestData, rdp::capability_sets::MajorPlatformType},
    session::{ActiveStageBuilder, ActiveStageOutput as Output, fast_path, image::DecodedImage},
};
use ironrdp_tokio::{self as transport, FramedWrite, TokioFramed};
use tokio::{
    net::TcpStream,
    time::{Duration, Instant, sleep_until, timeout},
};
use tokio_rustls::client::TlsStream;
use zeroize::Zeroize;

mod tls;

type Wire = TokioFramed<TlsStream<TcpStream>>;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    host: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    pin: String,
    #[serde(default)]
    graphical: bool,
}

impl Drop for Login {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

impl Login {
    fn destination(&self) -> Option<(String, u16)> {
        let (name, port) = match self.host.split_once(':') {
            Some((name, port))
                if !port.is_empty()
                    && port.len() <= 5
                    && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (name, port.parse().ok()?)
            }
            Some(_) => return None,
            None => (self.host.as_str(), 3389),
        };
        if port == 0
            || name.len() > 253
            || !name.split('.').all(|part| {
                (1..=63).contains(&part.len())
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
            || (!self.pin.is_empty()
                && (self.pin.len() != 64 || !self.pin.bytes().all(|c| c.is_ascii_hexdigit())))
            || self.username.len() > 512
            || self.username.chars().any(char::is_control)
            || self.password.contains('\0')
            || self.password.len() > 4096
            || (if self.graphical {
                !self.username.is_empty() || !self.password.is_empty()
            } else {
                self.username.trim().is_empty() || self.password.is_empty()
            })
        {
            return None;
        }
        Some((name.to_owned(), port))
    }
}

fn config(username: String, password: String, graphical: bool) -> connector::Config {
    let (domain, username) = match username.split_once('\\') {
        Some((d, u)) => (Some(d.to_owned()), u.to_owned()),
        None => (None, username),
    };
    connector::Config {
        credentials: Credentials::UsernamePassword { username, password },
        domain,
        enable_tls: graphical,
        enable_credssp: !graphical,
        request_data: Some(NegoRequestData::cookie("Desk".into())),
        autologon: false,
        desktop_size: DesktopSize {
            width: 1600,
            height: 900,
        },
        desktop_scale_factor: 0,
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        bitmap: None,
        client_build: 0,
        client_name: "Desk".into(),
        client_dir: r"C:\Windows\System32\mstscax.dll".into(),
        platform: if cfg!(windows) {
            MajorPlatformType::WINDOWS
        } else if cfg!(target_os = "macos") {
            MajorPlatformType::MACINTOSH
        } else {
            MajorPlatformType::UNIX
        },
        enable_server_pointer: true,
        pointer_software_rendering: true,
        enable_audio_playback: false,
        compression_type: None,
        multitransport_flags: None,
        performance_flags: Default::default(),
        hardware_id: None,
        license_cache: None,
        timezone_info: Default::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
    }
}

// This client connects only to the explicit RDP endpoint. Do not contact
// auxiliary destinations suggested by a peer or use ambient credentials.
struct DirectOnly;
impl transport::NetworkClient for DirectOnly {
    async fn send(
        &mut self,
        _: &connector::sspi::generator::NetworkRequest,
    ) -> connector::ConnectorResult<Vec<u8>> {
        Err(connector::ConnectorError::new(
            "external authentication service unavailable",
            ConnectorErrorKind::General,
        ))
    }
}

async fn connect(
    mut login: Login,
    (name, port): (String, u16),
) -> Result<(Wire, connector::ConnectionResult)> {
    let tcp = TcpStream::connect((name.as_str(), port))
        .await
        .map_err(|_| "RDP_UNREACHABLE")?;
    let addr = tcp.local_addr().map_err(|_| "RDP_UNREACHABLE")?;
    let _ = tcp.set_nodelay(true);
    let mut framed = TokioFramed::new(tcp);
    let mut client = connector::ClientConnector::new(
        config(String::new(), String::new(), login.graphical),
        addr,
    );
    let upgrade = transport::connect_begin(&mut framed, &mut client)
        .await
        .map_err(|e| {
            if login.graphical && matches!(e.kind(), ConnectorErrorKind::Negotiation(_)) {
                "RDP_NLA_REQUIRED"
            } else {
                "RDP_NEGOTIATION"
            }
        })?;
    let (socket, leftover) = framed.into_inner();
    if !leftover.is_empty() {
        return Err("RDP_NEGOTIATION");
    }
    let (tls, key) = tls::connect(socket, &name, &login.pin).await?;
    let mut framed = TokioFramed::new(tls);
    let upgraded = transport::mark_as_upgraded(upgrade, &mut client);
    if client.should_perform_credssp() == login.graphical {
        return Err("RDP_NEGOTIATION");
    }
    client.config = config(
        std::mem::take(&mut login.username),
        std::mem::take(&mut login.password),
        login.graphical,
    );
    let mut result = transport::connect_finalize(
        upgraded,
        client,
        &mut framed,
        &mut DirectOnly,
        name.into(),
        key,
        None,
    )
    .await
    .map_err(|e| match e.kind() {
        ConnectorErrorKind::AccessDenied | ConnectorErrorKind::Credssp(_) => "RDP_AUTH",
        _ => "RDP_NEGOTIATION",
    })?;
    // Do not retain a copy of the login in the reactivation state.
    result.activation_factory = ConnectionActivationFactory::new(
        config(String::new(), String::new(), login.graphical),
        result.io_channel_id,
        result.user_channel_id,
    );
    Ok((framed, result))
}

fn image(size: DesktopSize) -> Result<DecodedImage> {
    if size.width == 0 || size.height == 0 || size.width > 4096 || size.height > 2160 {
        return Err("RDP_DISPLAY");
    }
    Ok(DecodedImage::new(
        PixelFormat::BgrA32,
        size.width,
        size.height,
    ))
}

fn operations(event: Event, width: u16, height: u16) -> Vec<Operation> {
    use Operation::*;
    match event {
        Event::RequestSas(_) => vec![],
        Event::MouseMove(m) => vec![MouseMove(MousePosition {
            x: (m.x * f32::from(width - 1)).round() as u16,
            y: (m.y * f32::from(height - 1)).round() as u16,
        })],
        Event::MouseButton(b) => {
            let button = match b.button {
                1 => MouseButton::Left,
                2 => MouseButton::Right,
                3 => MouseButton::Middle,
                _ => return vec![],
            };
            vec![if b.down {
                MouseButtonPressed(button)
            } else {
                MouseButtonReleased(button)
            }]
        }
        Event::Key(k) => desk_input::windows_scan_code(k.usb_hid_usage)
            .map(|v| {
                let key = Scancode::from_u16(v);
                if k.down {
                    KeyPressed(key)
                } else {
                    KeyReleased(key)
                }
            })
            .into_iter()
            .collect(),
        Event::MouseWheel(w) => [(false, w.dx), (true, w.dy)]
            .into_iter()
            .filter(|(_, v)| *v != 0.0)
            .map(|(is_vertical, v)| {
                Operation::WheelRotations(ironrdp::input::WheelRotations {
                    is_vertical,
                    rotation_units: (v * 120.).clamp(-255., 255.) as i16,
                })
            })
            .collect(),
    }
}

async fn active(
    mut wire: Wire,
    result: connector::ConnectionResult,
    shared: &Shared,
    mut rx: mpsc::Receiver<Input>,
) -> Result<()> {
    let mut surface = image(result.desktop_size)?;
    let factory = result.activation_factory;
    let mut stage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();
    let mut keys = Database::new();
    // RDP often delivers many small tiles per frame. Copy the surface at
    // most once per display tick and only after a graphics update.
    let mut dirty = false;
    let mut present_at = Instant::now();
    let mut waiting = true;
    let mut first_frame_deadline = Instant::now() + Duration::from_secs(30);
    shared.lock().clear("waiting", "");
    loop {
        let outputs = tokio::select! {
            _ = sleep_until(first_frame_deadline), if waiting => return Err("ESTABLISH_TIMEOUT"),
            _ = sleep_until(present_at), if dirty => {
                let frame = Pixels {
                    width: surface.width().into(),
                    height: surface.height().into(),
                    bgra: surface.data().to_vec(),
                };
                shared.lock().publish(frame, true);
                dirty = false;
                waiting = false;
                present_at = Instant::now() + Duration::from_millis(16);
                continue;
            }
            packet = wire.read_pdu() => {
                let (action,bytes) = packet.map_err(|_|"CHANNEL_LOST")?;
                stage.process(&mut surface,action,&bytes)
            }
            input = rx.recv() => {
                let input = input.ok_or("BYE")?;
                if !shared.lock().accepts(input.generation) { continue; }
                let events = match input.event {
                    None => keys.release_all(),
                    Some(e) => keys.apply(operations(e,surface.width(),surface.height())),
                };
                stage.process_fastpath_input(&mut surface,&events)
            }
        }
        .map_err(|_| "RDP_DISPLAY")?;
        for output in outputs {
            match output {
                Output::ResponseFrame(data) => {
                    wire.write_all(&data).await.map_err(|_| "CHANNEL_LOST")?
                }
                Output::GraphicsUpdate(_) => dirty = true,
                Output::Terminate(_) => return Ok(()),
                Output::DeactivateAll => {
                    // Signing in may replace the logon surface. A new first frame
                    // must arrive before input or cached pixels become available.
                    shared.lock().clear("waiting", "");
                    dirty = false;
                    waiting = true;
                    keys = Database::new();
                    let mut sequence = factory.create();
                    let mut buf = ironrdp::core::WriteBuf::new();
                    let (size, share_id) = timeout(Duration::from_secs(20), async {
                        loop {
                            transport::single_sequence_step(&mut wire, &mut sequence, &mut buf)
                                .await
                                .map_err(|_| "RDP_DISPLAY")?;
                            if let ConnectionActivationState::Finalized {
                                desktop_size,
                                share_id,
                                ..
                            } = sequence.connection_activation_state()
                            {
                                break Ok::<_, &'static str>((desktop_size, share_id));
                            }
                        }
                    })
                    .await
                    .map_err(|_| "ESTABLISH_TIMEOUT")??;
                    surface = image(size)?;
                    first_frame_deadline = Instant::now() + Duration::from_secs(30);
                    stage.set_share_id(share_id);
                    stage.set_fastpath_processor(
                        fast_path::ProcessorBuilder {
                            user_channel_id: factory.user_channel_id(),
                            io_channel_id: factory.io_channel_id(),
                            share_id,
                            enable_server_pointer: true,
                            pointer_software_rendering: true,
                            bulk_decompressor: None,
                        }
                        .build(),
                    );
                }
                _ => {}
            }
        }
    }
}

/// Starts one interactive connection. No automatic authentication retries.
/// # Safety
/// The caller supplies a readable UTF-8 buffer of exactly len bytes for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn desk_rdp_open(data: *const u8, len: u32) -> u64 {
    if data.is_null() || !(1..=16384).contains(&len) {
        return 0;
    }
    let Ok(login) =
        serde_json::from_slice::<Login>(unsafe { std::slice::from_raw_parts(data, len as usize) })
    else {
        return 0;
    };
    let Some(dest) = login.destination() else {
        return 0;
    };
    let Some(runtime) = client::EXECUTOR.as_ref() else {
        return 0;
    };
    let (shared, rx) = Shared::new();
    let mut stop = shared.stop.subscribe();
    let id = register(shared.clone());
    let active_session = shared.clone();
    let task = runtime.spawn(async move {
        let work = async {
            let (wire, session) = timeout(Duration::from_secs(30), connect(login, dest))
                .await
                .map_err(|_| "ESTABLISH_TIMEOUT")??;
            active(wire, session, &active_session, rx).await
        };
        tokio::select! {
            biased;
            _ = stop.changed() => Ok(()),
            result = work => result,
        }
    });
    runtime.spawn(async move {
        let result = task.await.unwrap_or(Err("RDP_DISPLAY"));
        shared.lock().clear("ended", result.err().unwrap_or("BYE"));
    });
    id
}

#[cfg(test)]
mod tests;
