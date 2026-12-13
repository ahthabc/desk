// HID page 7 usage -> macOS virtual key, set-1 scan code (E0 prefix), Linux evdev.
// Xorg's evdev keymap adds 8. Keep left/right modifiers and keypad keys distinct.
pub(crate) fn key_code(usage: u32) -> Option<u16> {
    let (mac, win, linux) = codes(usage)?;
    if cfg!(target_os = "macos") {
        Some(mac)
    } else if cfg!(windows) {
        Some(win)
    } else {
        Some(linux + 8)
    }
}

pub fn windows_scan_code(usage: u32) -> Option<u16> {
    codes(usage).map(|(_, win, _)| win)
}

fn codes(usage: u32) -> Option<(u16, u16, u16)> {
    let usage = match usage {
        0x70000..=0x700ff => usage & 255,
        0..=255 => usage,
        _ => return None,
    };
    Some(match usage {
        0x04..=0x1d => [
            (0, 30, 30),
            (11, 48, 48),
            (8, 46, 46),
            (2, 32, 32),
            (14, 18, 18),
            (3, 33, 33),
            (5, 34, 34),
            (4, 35, 35),
            (34, 23, 23),
            (38, 36, 36),
            (40, 37, 37),
            (37, 38, 38),
            (46, 50, 50),
            (45, 49, 49),
            (31, 24, 24),
            (35, 25, 25),
            (12, 16, 16),
            (15, 19, 19),
            (1, 31, 31),
            (17, 20, 20),
            (32, 22, 22),
            (9, 47, 47),
            (13, 17, 17),
            (7, 45, 45),
            (16, 21, 21),
            (6, 44, 44),
        ][usage as usize - 4],
        0x1e..=0x27 => {
            let i = usage as usize - 0x1e;
            (
                [18, 19, 20, 21, 23, 22, 26, 28, 25, 29][i],
                i as u16 + 2,
                i as u16 + 2,
            )
        }
        0x28..=0x39 => [
            (36, 28, 28),
            (53, 1, 1),
            (51, 14, 14),
            (48, 15, 15),
            (49, 57, 57),
            (27, 12, 12),
            (24, 13, 13),
            (33, 26, 26),
            (30, 27, 27),
            (42, 43, 43),
            (42, 43, 43),
            (41, 39, 39),
            (39, 40, 40),
            (50, 41, 41),
            (43, 51, 51),
            (47, 52, 52),
            (44, 53, 53),
            (57, 58, 58),
        ][usage as usize - 0x28],
        0x3a..=0x45 => {
            let i = usage as usize - 0x3a;
            let scan = if i < 10 { 59 } else { 77 } + i as u16;
            (
                [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111][i],
                scan,
                scan,
            )
        }
        0x46 => (105, 0xe037, 99),
        0x47 => (107, 70, 70),
        0x49..=0x52 => [
            (114, 0xe052, 110),
            (115, 0xe047, 102),
            (116, 0xe049, 104),
            (117, 0xe053, 111),
            (119, 0xe04f, 107),
            (121, 0xe051, 109),
            (124, 0xe04d, 106),
            (123, 0xe04b, 105),
            (125, 0xe050, 108),
            (126, 0xe048, 103),
        ][usage as usize - 0x49],
        0x53..=0x64 => [
            (71, 69, 69),
            (75, 0xe035, 98),
            (67, 55, 55),
            (78, 74, 74),
            (69, 78, 78),
            (76, 0xe01c, 96),
            (83, 79, 79),
            (84, 80, 80),
            (85, 81, 81),
            (86, 75, 75),
            (87, 76, 76),
            (88, 77, 77),
            (89, 71, 71),
            (91, 72, 72),
            (92, 73, 73),
            (82, 82, 82),
            (65, 83, 83),
            (10, 86, 86),
        ][usage as usize - 0x53],
        0xe0..=0xe7 => [
            (59, 29, 29),
            (56, 42, 42),
            (58, 56, 56),
            (55, 0xe05b, 125),
            (62, 0xe01d, 97),
            (60, 54, 54),
            (61, 0xe038, 100),
            (54, 0xe05c, 126),
        ][usage as usize - 0xe0],
        _ => return None,
    })
}

pub(crate) fn position(fraction: f32, size: u32) -> Option<u32> {
    if !(0.0..=1.0).contains(&fraction) {
        return None;
    }
    Some((f64::from(fraction) * f64::from(size.checked_sub(1)?)).round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keyboard_usages_are_physical_and_never_truncated() {
        #[cfg(target_os = "macos")]
        let a = 0;
        #[cfg(target_os = "windows")]
        let a = 30;
        #[cfg(target_os = "linux")]
        let a = 38;
        assert_eq!(key_code(4), Some(a));
        assert_eq!(key_code(0x70004), Some(a));
        for bad in [0, 3, 0xffff, 0x10004, 0xa0000004] {
            assert_eq!(key_code(bad), None);
        }
        assert_ne!(key_code(0xe0), key_code(0xe4));
        assert_ne!(key_code(0x28), key_code(0x58));
    }

    #[test]
    fn rejects_invalid_coordinates_and_maps_edges_to_pixels() {
        for bad in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            assert_eq!(position(bad, 10), None);
        }
        assert_eq!(position(0.0, 0), None);
        assert_eq!(position(0.0, 1920), Some(0));
        assert_eq!(position(1.0, 1920), Some(1919));
        assert_eq!(position(0.5, 3), Some(1));
    }
}
