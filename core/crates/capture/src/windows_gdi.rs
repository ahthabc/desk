//! Primary display fallback for drivers without DXGI desktop duplication.
//! The same session and input desktop guards surround both capture paths.
use super::{Pixels, Result, ensure, pixel_bytes};
use windows::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub(super) fn dimensions() -> Result<(u32, u32)> {
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut mode).ok()? };
    pixel_bytes(mode.dmPelsWidth, mode.dmPelsHeight)?;
    Ok((mode.dmPelsWidth, mode.dmPelsHeight))
}

#[derive(Default)]
struct Surface {
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            // Destroy the memory DC first so even a failed blit deselects the bitmap.
            if !self.memory.is_invalid() {
                let _ = DeleteDC(self.memory);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
            if !self.screen.is_invalid() {
                ReleaseDC(None, self.screen);
            }
        }
    }
}

fn draw_cursor(dc: HDC) {
    let mut cursor = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    let mut info = ICONINFO::default();
    unsafe {
        if GetCursorInfo(&mut cursor).is_err() || cursor.flags != CURSOR_SHOWING {
            return;
        }
        let icon = HICON(cursor.hCursor.0);
        if GetIconInfo(icon, &mut info).is_err() {
            return;
        }
        let mut point = cursor.ptScreenPos;
        let _ = GetPhysicalCursorPos(&mut point);
        let _ = DrawIconEx(
            dc,
            point.x.saturating_sub(info.xHotspot as i32),
            point.y.saturating_sub(info.yHotspot as i32),
            icon,
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
        for bitmap in [info.hbmMask, info.hbmColor] {
            if !bitmap.is_invalid() {
                let _ = DeleteObject(bitmap.into());
            }
        }
    }
}

pub(super) fn read() -> Result<Pixels> {
    let (width, height) = dimensions()?;
    let (w, h) = (width as i32, height as i32);
    let mut bgra = vec![0; pixel_bytes(width, height)?];
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // Top-down, 32-bit rows with no alignment padding.
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut surface = Surface {
            screen: GetDC(None),
            ..Default::default()
        };
        ensure!(!surface.screen.is_invalid(), "screen DC unavailable");
        surface.memory = CreateCompatibleDC(Some(surface.screen));
        let dc = surface.memory;
        ensure!(!dc.is_invalid(), "memory DC unavailable");
        surface.bitmap = CreateCompatibleBitmap(surface.screen, w, h);
        ensure!(!surface.bitmap.is_invalid(), "screen bitmap unavailable");
        let previous = SelectObject(dc, surface.bitmap.into());
        ensure!(!previous.is_invalid(), "cannot select screen bitmap");
        BitBlt(
            dc,
            0,
            0,
            w,
            h,
            Some(surface.screen),
            0,
            0,
            SRCCOPY | CAPTUREBLT,
        )?;
        draw_cursor(dc);
        ensure!(
            !SelectObject(dc, previous).is_invalid(),
            "cannot deselect screen bitmap"
        );
        ensure!(
            GetDIBits(
                dc,
                surface.bitmap,
                0,
                height,
                Some(bgra.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS
            ) == h,
            "incomplete screen bitmap"
        );
    }
    Ok(Pixels {
        width,
        height,
        bgra,
    })
}
