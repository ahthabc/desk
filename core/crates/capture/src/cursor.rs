use desk_codec::Pixels;
#[test]
fn blends_premultiplied_pixels_and_clips_at_display_edges() {
    let mut frame = Pixels {
        width: 2,
        height: 1,
        bgra: vec![100, 100, 100, 255, 0, 0, 0, 255],
    };
    for (x, y) in [(-1, 0), (2, 0), (0, -1), (0, 1)] {
        blend(&mut frame, x, y, 0xffffffff);
    }
    blend(&mut frame, 0, 0, 0x80402000);
    blend(&mut frame, 1, 0, 0xff112233);
    assert_eq!(frame.bgra, [50, 82, 114, 255, 51, 34, 17, 255]);
}

pub(crate) fn blend(dst: &mut Pixels, x: i32, y: i32, argb: u32) {
    if x < 0 || y < 0 || x as u32 >= dst.width || y as u32 >= dst.height {
        return;
    }
    let idx = ((y as u32 * dst.width + x as u32) * 4) as usize;
    let alpha = argb >> 24;
    for (out, src) in dst.bgra[idx..idx + 3].iter_mut().zip(argb.to_le_bytes()) {
        let background = (u32::from(*out) * (255 - alpha) + 127) / 255;
        *out = src.saturating_add(background as u8);
    }
}

#[cfg(any(windows, test))]
pub(crate) struct Pointer<'a> {
    pub kind: u32,
    pub width: usize,
    pub height: usize,
    pub pitch: usize,
    pub bytes: &'a [u8],
}
#[cfg(any(windows, test))]
impl Pointer<'_> {
    pub fn draw(&self, frame: &mut Pixels, left: i32, top: i32) -> anyhow::Result<()> {
        use anyhow::ensure;
        let mono = self.kind == 1;
        let rows = if mono { self.height / 2 } else { self.height };
        let row_bytes = if mono {
            self.width.div_ceil(8)
        } else {
            self.width.saturating_mul(4)
        };
        ensure!(
            matches!(self.kind, 1 | 2 | 4)
                && self.pitch >= row_bytes
                && self.pitch.saturating_mul(self.height) <= self.bytes.len(),
            "invalid DXGI cursor"
        );
        for y in 0..rows {
            for x in 0..self.width {
                let (dx, dy) = (left.saturating_add(x as i32), top.saturating_add(y as i32));
                if dx < 0 || dy < 0 || dx as u32 >= frame.width || dy as u32 >= frame.height {
                    continue;
                }
                let offset = (dy as usize * frame.width as usize + dx as usize) * 4;
                let pixel = &mut frame.bgra[offset..offset + 3];
                if mono {
                    let at = y * self.pitch + x / 8;
                    let bit = 0x80 >> (x % 8);
                    let and = if self.bytes[at] & bit != 0 { 255 } else { 0 };
                    let xor = if self.bytes[at + rows * self.pitch] & bit != 0 {
                        255
                    } else {
                        0
                    };
                    for out in pixel {
                        *out = (*out & and) ^ xor;
                    }
                } else {
                    let at = y * self.pitch + x * 4;
                    let src = &self.bytes[at..at + 4];
                    if self.kind == 4 {
                        for (out, &value) in pixel.iter_mut().zip(src) {
                            *out = if src[3] == 0 { value } else { *out ^ value };
                        }
                    } else {
                        let mut color = [0; 4];
                        for (out, &value) in color.iter_mut().zip(src) {
                            *out = ((u16::from(value) * u16::from(src[3]) + 127) / 255) as u8;
                        }
                        color[3] = src[3];
                        blend(frame, dx, dy, u32::from_le_bytes(color));
                    }
                }
            }
        }
        Ok(())
    }
}
#[test]
fn dxgi_cursor_masks_and_bad_pitches() {
    let mut frame = Pixels {
        width: 2,
        height: 1,
        bgra: vec![1, 2, 3, 255, 4, 5, 6, 255],
    };
    let mut cursor = Pointer {
        kind: 1,
        width: 2,
        height: 2,
        pitch: 1,
        bytes: &[0x80, 0xc0],
    };
    cursor.draw(&mut frame, 0, 0).unwrap();
    assert_eq!(frame.bgra, [254, 253, 252, 255, 255, 255, 255, 255]);
    cursor = Pointer {
        kind: 4,
        width: 2,
        height: 1,
        pitch: 8,
        bytes: &[4, 3, 2, 0, 0, 255, 0, 255],
    };
    cursor.draw(&mut frame, 0, 0).unwrap();
    assert_eq!(frame.bgra, [4, 3, 2, 255, 255, 0, 255, 255]);
    cursor.pitch = 7;
    assert!(cursor.draw(&mut frame, 0, 0).is_err());
}
