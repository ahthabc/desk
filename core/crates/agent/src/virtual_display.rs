use sha2::{Digest, Sha256};

pub(crate) struct Package {
    pub url: &'static str,
    digest: &'static str,
    size: usize,
}
impl Package {
    pub fn valid(&self, data: &[u8]) -> bool {
        self.size == data.len() && self.digest == hex::encode(Sha256::digest(data))
    }
}

// Driver-only release. Never install a mutable "latest" URL.
pub(crate) fn package(arch: &str) -> Option<Package> {
    match arch {
        "x86_64" => Some(Package {
            url: "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3/VirtualDisplayDriver-x64.Driver.Only.zip",
            digest: "9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066",
            size: 189381,
        }),
        "aarch64" => Some(Package {
            url: "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3/VirtualDisplayDriver-ARM64.Driver.Only.zip",
            digest: "7cab01391c58219fd37d04d01114a1f9b55241c321b3b0b074ffbaa3868c2274",
            size: 186428,
        }),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unknown_or_modified_display_packages() {
        assert!(package("x86").is_none());
        for arch in ["x86_64", "aarch64"] {
            let pkg = package(arch).unwrap();
            assert!(!pkg.valid(b"corrupt"));
            assert!(pkg.url.starts_with("https://github.com/VirtualDrivers/"));
            if let Ok(folder) = std::env::var("DESK_TEST_DRIVER_PACKAGES") {
                let file = if arch == "x86_64" {
                    "driver-x64.zip"
                } else {
                    "driver-ARM64.zip"
                };
                let mut data = std::fs::read(std::path::Path::new(&folder).join(file)).unwrap();
                assert!(pkg.valid(&data));
                data[123] ^= 1;
                assert!(!pkg.valid(&data));
            }
        }
    }
}
