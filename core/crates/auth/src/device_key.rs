//! 设备密钥：一台设备一对 Ed25519 密钥，入网时生成。设计 4.1 节。

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;

/// 设备向信令服务器证明身份时，签名内容是这个前缀加上服务端给的随机数。
pub const SIGNAL_AUTH_CONTEXT: &[u8] = b"desk-signal-v1";

/// 设备私钥。
pub struct DeviceKey {
    signing: SigningKey,
}

impl DeviceKey {
    /// 生成一把新的设备密钥。
    pub fn generate() -> Self {
        Self {
            signing: SigningKey::generate(&mut OsRng),
        }
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(&seed),
        }
    }

    /// 公钥。入网时上报给服务端，作为设备身份。
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    /// 对信令认证挑战签名：Ed25519("desk-signal-v1" || nonce)。
    pub fn sign_signal_challenge(&self, nonce: &[u8]) -> [u8; 64] {
        let mut message = Vec::with_capacity(SIGNAL_AUTH_CONTEXT.len() + nonce.len());
        message.extend_from_slice(SIGNAL_AUTH_CONTEXT);
        message.extend_from_slice(nonce);
        self.signing.sign(&message).to_bytes()
    }

    /// 把私钥写到 `path`。文件已存在时报错，不覆盖。
    ///
    /// 文件内容是种子的十六进制。Unix 上以 0600 创建文件。
    /// Windows 文件继承父目录权限。系统服务的目录 ACL 与机器级 DPAPI 加密由子项目 4 实现。
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        let mut seed = hex::encode(self.signing.to_bytes());
        seed.push('\n');
        if let Err(error) = file.write_all(seed.as_bytes()) {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(error);
        }
        Ok(())
    }

    /// 从 `path` 读取私钥。
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        let bytes =
            hex::decode(text.trim()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let seed: [u8; 32] = bytes.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "device key must be 32 bytes")
        })?;
        Ok(Self::from_seed(seed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, VerifyingKey};

    #[test]
    fn generated_keys_are_different() {
        assert_ne!(
            DeviceKey::generate().public_key_bytes(),
            DeviceKey::generate().public_key_bytes()
        );
    }

    #[test]
    fn signal_challenge_signature_covers_context_and_nonce() {
        let key = DeviceKey::from_seed([5u8; 32]);
        let nonce = b"server-nonce";

        let signature = Signature::from_bytes(&key.sign_signal_challenge(nonce));

        let verifying = VerifyingKey::from_bytes(&key.public_key_bytes()).unwrap();
        let mut message = SIGNAL_AUTH_CONTEXT.to_vec();
        message.extend_from_slice(nonce);
        assert!(verifying.verify_strict(&message, &signature).is_ok());
        // 不带前缀的随机数不能通过验签。
        assert!(verifying.verify_strict(nonce, &signature).is_err());
    }

    #[test]
    fn save_then_load_returns_the_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("device.key");
        let key = DeviceKey::generate();

        key.save(&path).unwrap();
        let loaded = DeviceKey::load(&path).unwrap();

        assert_eq!(key.public_key_bytes(), loaded.public_key_bytes());
    }

    #[cfg(unix)]
    #[test]
    fn saved_key_file_is_readable_by_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");

        DeviceKey::generate().save(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn save_refuses_to_overwrite_an_existing_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");
        DeviceKey::generate().save(&path).unwrap();

        let error = DeviceKey::generate().save(&path).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn load_reports_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();

        let error = DeviceKey::load(&dir.path().join("missing.key"))
            .err()
            .unwrap();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn load_rejects_a_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");
        fs::write(&path, "not hex").unwrap();

        let error = DeviceKey::load(&path).err().unwrap();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
