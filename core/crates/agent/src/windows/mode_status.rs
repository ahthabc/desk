//! Public UI hint only. Authorization always reads the protected service store.
use super::*;
use sha2::{Digest, Sha256};

const VALUE: &str = "UnattendedStatusV1";
// One atomic registry value: mode byte followed by SHA-256 of the owner's SID.
type View = [u8; 33];

fn encode(owner: Option<(&str, bool)>) -> View {
    let mut bytes = [0; 33];
    if let Some((sid, limited)) = owner {
        bytes[0] = if limited { 2 } else { 1 };
        bytes[1..].copy_from_slice(&Sha256::digest(sid.as_bytes()));
    }
    bytes
}

fn describe(view: Option<View>, user: &str) -> Result<&'static str> {
    let bytes = view.context("系统服务未提供远控模式，请检查服务版本和运行状态")?;
    if bytes == [0; 33] {
        return Ok("assistance");
    }
    ensure!(
        matches!(bytes[0], 1 | 2) && bytes[1..] != [0; 32],
        "系统服务的远控模式无效"
    );
    if bytes[1..] != Sha256::digest(user.as_bytes())[..] {
        return Ok("other");
    }
    Ok(if bytes[0] == 2 {
        "limited"
    } else {
        "unattended"
    })
}

fn open(access: u32) -> Result<Key> {
    let mut opened = null_mut();
    unsafe {
        win(RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(service_key()).as_ptr(),
            0,
            access,
            &mut opened,
        ))?;
    }
    Ok(Key(opened))
}

fn read(key: &Key) -> Result<Option<View>> {
    let mut bytes = [0; 33];
    let mut size = bytes.len() as u32;
    let mut kind = 0;
    let result = unsafe {
        RegQueryValueExW(
            key.0,
            wide(VALUE).as_ptr(),
            null(),
            &mut kind,
            bytes.as_mut_ptr(),
            &mut size,
        )
    };
    if matches!(result, ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA) {
        return Ok(None);
    }
    win(result)?;
    Ok((kind == REG_BINARY && size as usize == bytes.len()).then_some(bytes))
}

pub(super) fn publish(owner: Option<(&str, bool)>) -> Result<()> {
    let key = open(KEY_QUERY_VALUE | KEY_SET_VALUE)?;
    let bytes = encode(owner);
    if read(&key)? == Some(bytes) {
        return Ok(());
    }
    unsafe {
        win(RegSetValueExW(
            key.0,
            wide(VALUE).as_ptr(),
            0,
            REG_BINARY,
            bytes.as_ptr(),
            bytes.len() as u32,
        ))
    }
}

pub(super) fn status() -> Result<&'static str> {
    describe(read(&open(KEY_QUERY_VALUE)?)?, &elevation::user_sid()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_is_relative_to_the_windows_user() -> Result<()> {
        let owner = "S-1-5-21-1-2-3-1000";
        let other = "S-1-5-21-1-2-3-1001";
        assert_eq!(describe(Some(encode(None)), owner)?, "assistance");
        for (limited, label) in [(true, "limited"), (false, "unattended")] {
            let view = encode(Some((owner, limited)));
            assert_eq!(view[1..], Sha256::digest(owner.as_bytes())[..]);
            assert_eq!(describe(Some(view), owner)?, label);
            assert_eq!(describe(Some(view), other)?, "other");
        }
        Ok(())
    }

    #[test]
    fn missing_or_invalid_data_is_not_a_mode() {
        let mut no_owner = [0; 33];
        no_owner[0] = 1;
        let mut unexpected_owner = [1; 33];
        unexpected_owner[0] = 0;
        for view in [None, Some(no_owner), Some(unexpected_owner), Some([3; 33])] {
            assert!(describe(view, "S-1-5-21-1-2-3-1000").is_err());
        }
    }
}
