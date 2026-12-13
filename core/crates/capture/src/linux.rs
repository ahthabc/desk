use super::*;
pub(crate) use crate::logind::check;
pub use crate::logind::{peer_session, session_id};
use std::{fs::File, os::unix::fs::FileExt};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::{ConnectionExt as _, MonitorInfo},
        shm::ConnectionExt as _,
        xfixes::ConnectionExt as _,
        xproto::{ImageFormat, ImageOrder},
    },
    rust_connection::RustConnection,
};

/// Both capture and XTest use the same RandR region on the root window.
pub fn primary(conn: &RustConnection, root: u32) -> Result<MonitorInfo> {
    let monitors = conn.randr_get_monitors(root, true)?.reply()?.monitors;
    let single = monitors.len() == 1;
    monitors
        .into_iter()
        .find(|m| single || m.primary)
        .context("no primary RandR monitor")
}
pub fn dimensions() -> Result<(u32, u32)> {
    let (conn, screen) = x11rb::connect(None)?;
    let m = primary(&conn, conn.setup().roots[screen].root)?;
    Ok((m.width.into(), m.height.into()))
}
pub(crate) struct Source {
    conn: RustConnection,
    root: u32,
    monitor: MonitorInfo,
    seg: u32,
    file: File,
}
impl Source {
    pub fn new() -> Result<Self> {
        let (conn, index) = x11rb::connect(None)?;
        let setup = conn.setup();
        let screen = &setup.roots[index];
        ensure!(
            setup.image_byte_order == ImageOrder::LSB_FIRST
                && screen.root_depth == 24
                && setup
                    .pixmap_formats
                    .iter()
                    .any(|f| f.depth == 24 && f.bits_per_pixel == 32)
                && screen
                    .allowed_depths
                    .iter()
                    .flat_map(|d| &d.visuals)
                    .any(|v| v.visual_id == screen.root_visual
                        && (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)),
            "unsupported X11 visual"
        );
        let root = screen.root;
        let monitor = primary(&conn, root)?;
        conn.xfixes_query_version(4, 0)?.reply()?;
        conn.shm_query_version()?.reply()?;
        let seg = conn.generate_id()?;
        let len = pixel_bytes(monitor.width.into(), monitor.height.into())?;
        let file = File::from(
            conn.shm_create_segment(seg, len as u32, false)?
                .reply()?
                .shm_fd,
        );
        Ok(Self {
            conn,
            root,
            monitor,
            seg,
            file,
        })
    }
    pub fn read(&mut self, _force: bool) -> Result<Option<Pixels>> {
        let m = &self.monitor;
        let current = primary(&self.conn, self.root)?;
        let region = |m: &MonitorInfo| (m.name, m.x, m.y, m.width, m.height);
        ensure!(region(m) == region(&current), "primary monitor changed");
        let (width, height) = (m.width.into(), m.height.into());
        let size = pixel_bytes(width, height)?;
        let request = self.conn.shm_get_image(
            self.root,
            m.x,
            m.y,
            m.width,
            m.height,
            u32::MAX,
            ImageFormat::Z_PIXMAP.into(),
            self.seg,
            0,
        )?;
        let cursor = self.conn.xfixes_get_cursor_image()?;
        ensure!(
            request.reply()?.size as usize == size,
            "bad XShm image size"
        );
        let mut bgra = vec![0; size];
        self.file.read_exact_at(&mut bgra, 0)?;
        for a in bgra.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
        let mut frame = Pixels {
            width,
            height,
            bgra,
        };
        let c = cursor.reply()?;
        let left = i32::from(c.x) - i32::from(c.xhot) - i32::from(m.x);
        let top = i32::from(c.y) - i32::from(c.yhot) - i32::from(m.y);
        if c.width != 0 {
            for (i, argb) in c.cursor_image.into_iter().enumerate() {
                cursor::blend(
                    &mut frame,
                    left + (i as i32 % i32::from(c.width)),
                    top + i as i32 / i32::from(c.width),
                    argb,
                );
            }
        }
        Ok(Some(frame))
    }
}

#[test]
#[ignore = "requires a disposable Xvfb container"]
fn xvfb_captures_primary_with_cursor() -> Result<()> {
    ensure!(
        std::env::var("DESK_TEST_XVFB")? == "1" && std::env::var("DISPLAY")? == ":99",
        "isolated Xvfb required"
    );
    let mut source = Source::new()?;
    let frame = source.read(true)?.unwrap();
    assert_eq!((frame.width, frame.height), (800, 600));
    assert!(frame.bgra.chunks_exact(4).any(|p| p[..3] != [0, 0, 0]));
    Ok(())
}
