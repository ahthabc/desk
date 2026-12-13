//! 设备密钥：一台设备一对 Ed25519 密钥，入网时生成。设计 4.1 节。

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use ed25519_dalek::pkcs8::{self, EncodePrivateKey, PublicKeyBytes};
use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;
use rustls_pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, SubjectPublicKeyInfoDer,
};
use tempfile::NamedTempFile;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TlsIdentityError {
    #[error("encode private key: {0}")]
    PrivateKey(#[from] pkcs8::Error),
    #[error("create self-signed certificate: {0}")]
    Certificate(#[from] rcgen::Error),
}

/// 只接受 Ed25519 的算法标识和 32 字节公钥。
pub fn ed25519_public_key(spki: &SubjectPublicKeyInfoDer<'_>) -> Option<[u8; 32]> {
    PublicKeyBytes::try_from(spki.as_ref())
        .ok()
        .map(|key| key.to_bytes())
}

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

    /// 设备身份和每次会话的主控端临时身份都使用自己的密钥自签（设计 4.6 节）。
    pub fn tls_identity(
        &self,
    ) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>), TlsIdentityError> {
        let key = PrivatePkcs8KeyDer::from(self.signing.to_pkcs8_der()?.as_bytes().to_vec());
        let signer = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&key, &rcgen::PKCS_ED25519)?;
        let certificate =
            rcgen::CertificateParams::new(vec!["desk".into()])?.self_signed(&signer)?;
        Ok((certificate.into(), key.into()))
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
        let parent = key_parent(path);
        #[cfg(unix)]
        ensure_key_directory(parent)?;
        #[cfg(not(unix))]
        fs::create_dir_all(parent)?;
        let mut file = NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        let mut seed = hex::encode(self.signing.to_bytes());
        seed.push('\n');
        file.write_all(seed.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path).map_err(|error| error.error)?;
        #[cfg(unix)]
        sync_key_directory(parent)?;
        Ok(())
    }

    /// 从 `path` 读取私钥。Unix 上拒绝组或其他用户有读写权限的文件。
    pub fn load(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        if !fs::metadata(path)?.is_file() {
            // 打开命名管道可能阻塞，因此先排除路径当前指向的特殊文件。
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "device key must be a regular file",
            ));
        }
        let mut file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "device key must be a regular file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o066 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "device key must not be readable or writable by group or others",
                ));
            }
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        let bytes =
            hex::decode(text.trim()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let seed: [u8; 32] = bytes.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "device key must be 32 bytes")
        })?;
        Ok(Self::from_seed(seed))
    }
}

fn key_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(unix)]
fn ensure_key_directory(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    let parent = key_parent(dir);
    let sync_parent = match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => parent != dir,
        _ => false,
    };
    // 只追溯到最近一层已有目录。并发创建同一目录时也同步其目录项。
    if sync_parent {
        ensure_key_directory(parent)?;
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if sync_parent {
        sync_key_directory(parent)?;
    }
    Ok(())
}

#[cfg(unix)]
fn sync_key_directory(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("sync key directory {}: {error}", dir.display()),
            )
        })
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
        let mut message = b"desk-signal-v1".to_vec();
        message.extend_from_slice(nonce);
        assert!(verifying.verify_strict(&message, &signature).is_ok());
        // 不带前缀的随机数不能通过验签。
        assert!(verifying.verify_strict(nonce, &signature).is_err());
    }

    #[test]
    fn save_then_load_returns_the_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys").join("nested").join("device.key");
        let key = DeviceKey::generate();

        key.save(&path).unwrap();
        let loaded = DeviceKey::load(&path).unwrap();

        assert_eq!(key.public_key_bytes(), loaded.public_key_bytes());
    }

    #[cfg(unix)]
    #[test]
    fn new_key_directories_are_private_and_existing_parents_are_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("existing");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o750)).unwrap();
        let keys = parent.join("keys");
        let nested = keys.join("nested");
        DeviceKey::generate()
            .save(&nested.join("device.key"))
            .unwrap();
        for (path, mode) in [(&parent, 0o750), (&keys, 0o700), (&nested, 0o700)] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn save_reports_directory_sync_errors() {
        use std::os::unix::fs::PermissionsExt;

        for (nested, published) in [("", true), ("keys/nested", false)] {
            let dir = tempfile::tempdir().unwrap();
            let parent = dir.path();
            fs::set_permissions(parent, fs::Permissions::from_mode(0o300)).unwrap();
            // Permit creating entries while denying the read-open needed for syncing.
            let can_open = fs::File::open(parent).is_ok();
            let path = parent.join(nested).join("device.key");
            let result = if can_open {
                None
            } else {
                Some(DeviceKey::generate().save(&path))
            };
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();

            let Some(result) = result else { return };
            let error = result.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains("sync key directory"), "{error}");
            assert_eq!(path.is_file(), published);
        }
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
    fn concurrent_saves_keep_the_winning_key_and_leave_no_temporary_files() {
        use std::sync::Barrier;
        use std::thread;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("keys").join("nested");
        let path = dir.join("device.key");
        let barrier = Barrier::new(2);
        let (first, second) = thread::scope(|scope| {
            let save = |seed| {
                let key = DeviceKey::from_seed([seed; 32]);
                barrier.wait();
                key.save(&path).map(|()| key.public_key_bytes())
            };
            let first = scope.spawn(move || save(1));
            let second = scope.spawn(move || save(2));
            (first.join().unwrap(), second.join().unwrap())
        });

        let (winner, error) = match (first, second) {
            (Ok(key), Err(error)) | (Err(error), Ok(key)) => (key, error),
            results => panic!("expected exactly one successful save, got {results:?}"),
        };
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(DeviceKey::load(&path).unwrap().public_key_bytes(), winner);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_group_or_other_read_or_write_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");
        DeviceKey::generate().save(&path).unwrap();

        for mode in [0o640, 0o620, 0o604, 0o602] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let error = DeviceKey::load(&path).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_a_directory() {
        let dir = tempfile::tempdir().unwrap();

        let error = DeviceKey::load(dir.path()).err().unwrap();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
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
        DeviceKey::generate().save(&path).unwrap();
        fs::write(&path, "not hex").unwrap();

        let error = DeviceKey::load(&path).err().unwrap();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
