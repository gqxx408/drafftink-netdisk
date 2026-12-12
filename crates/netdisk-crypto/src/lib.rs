//! L3+ 独立密钥环与封装加密。
//!
//! KEK 只存在于服务端独立目录（NETDISK_KEY_DIR），与 drafftink-id 的 RS256 密钥、
//! Silo 凭据、PostgreSQL 元数据完全隔离。数据库只存封装后的 DEK；明文 DEK 仅通过
//! 授权响应下发给客户端 core，由客户端在上传前加密字节、下载后解密。

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::RwLock,
};

use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use netdisk_ports::{
    error::{NetError, NetResult},
    EncryptionGrant, EncryptionPort, Sensitivity, WrappedDek,
};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};

const ALGORITHM: &str = "AES-256-GCM";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

pub fn aad(school_id: &str, owner_id: &str, content_hash: &str) -> String {
    format!("drafftink-drive:v1:{school_id}:{owner_id}:{content_hash}")
}

pub struct DriveKeyRing {
    dir: PathBuf,
    state: RwLock<KeyState>,
}

struct KeyState {
    active_id: String,
    active: [u8; KEY_LEN],
    retired: HashMap<String, [u8; KEY_LEN]>,
}

impl DriveKeyRing {
    /// 打开独立密钥环；首次运行生成 KEK。目录不得与 ID_KEY_DIR 相同。
    pub fn open(dir: impl AsRef<Path>) -> NetResult<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir).map_err(|_| NetError::Storage)?;
        let path = dir.join("current.key");
        let key = if path.exists() {
            let bytes = fs::read(&path).map_err(|_| NetError::Storage)?;
            bytes.as_slice().try_into().map_err(|_| NetError::Storage)?
        } else {
            let mut key = [0u8; KEY_LEN];
            OsRng.fill_bytes(&mut key);
            write_secret(&path, &key)?;
            key
        };
        let active_id = key_id(&key);
        let ring = Self {
            dir,
            state: RwLock::new(KeyState {
                active_id,
                active: key,
                retired: HashMap::new(),
            }),
        };
        ring.load_retired()?;
        Ok(ring)
    }

    pub fn active_key_id(&self) -> String {
        self.state
            .read()
            .map(|s| s.active_id.clone())
            .unwrap_or_default()
    }

    /// 轮换 KEK：旧密钥保留用于解封在途文件，不重加密历史对象。
    pub fn rotate(&self) -> NetResult<String> {
        let mut new_key = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut new_key);
        let new_id = key_id(&new_key);
        let mut state = self.state.write().map_err(|_| NetError::Internal)?;
        let old_id = state.active_id.clone();
        let old_key = state.active;
        let retired_dir = self.dir.join("retired");
        fs::create_dir_all(&retired_dir).map_err(|_| NetError::Storage)?;
        write_secret(&retired_dir.join(format!("{old_id}.key")), &old_key)?;
        write_secret(&self.dir.join("current.key"), &new_key)?;
        state.retired.insert(old_id, old_key);
        state.active_id = new_id.clone();
        state.active = new_key;
        Ok(new_id)
    }

    fn load_retired(&self) -> NetResult<()> {
        let retired_dir = self.dir.join("retired");
        if !retired_dir.exists() {
            return Ok(());
        }
        let mut state = self.state.write().map_err(|_| NetError::Internal)?;
        for entry in fs::read_dir(&retired_dir).map_err(|_| NetError::Storage)? {
            let path = entry.map_err(|_| NetError::Storage)?.path();
            if path.extension().and_then(|v| v.to_str()) != Some("key") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|v| v.to_str()) else {
                continue;
            };
            let bytes = fs::read(&path).map_err(|_| NetError::Storage)?;
            if let Ok(key) = bytes.as_slice().try_into() {
                state.retired.insert(id.to_owned(), key);
            }
        }
        Ok(())
    }

    fn key_for(&self, id: &str) -> NetResult<[u8; KEY_LEN]> {
        let state = self.state.read().map_err(|_| NetError::Internal)?;
        if id == state.active_id {
            return Ok(state.active);
        }
        state.retired.get(id).copied().ok_or(NetError::Storage)
    }

    fn seal(
        &self,
        key_id: &str,
        nonce: &[u8; NONCE_LEN],
        aad: &str,
        plain: &[u8],
    ) -> NetResult<Vec<u8>> {
        let key = self.key_for(key_id)?;
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| NetError::Internal)?;
        let mut buffer = plain.to_vec();
        cipher
            .encrypt_in_place(Nonce::from_slice(nonce), aad.as_bytes(), &mut buffer)
            .map_err(|_| NetError::Internal)?;
        Ok(buffer)
    }

    fn open_sealed(
        &self,
        key_id: &str,
        nonce: &[u8; NONCE_LEN],
        aad: &str,
        cipher: &[u8],
    ) -> NetResult<Vec<u8>> {
        let key = self.key_for(key_id)?;
        let aes = Aes256Gcm::new_from_slice(&key).map_err(|_| NetError::Internal)?;
        let mut buffer = cipher.to_vec();
        aes.decrypt_in_place(Nonce::from_slice(nonce), aad.as_bytes(), &mut buffer)
            .map_err(|_| NetError::Internal)?;
        Ok(buffer)
    }
}

impl EncryptionPort for DriveKeyRing {
    fn issue_grant(
        &self,
        school_id: &str,
        owner_id: &str,
        content_hash: &str,
        sensitivity: Sensitivity,
    ) -> NetResult<(EncryptionGrant, WrappedDek)> {
        if !sensitivity.requires_encryption() {
            return Ok((
                EncryptionGrant {
                    algorithm: ALGORITHM.to_owned(),
                    key_id: String::new(),
                    dek_b64: String::new(),
                    nonce_b64: String::new(),
                    aad: String::new(),
                },
                WrappedDek {
                    key_id: String::new(),
                    nonce_b64: String::new(),
                    ciphertext_b64: String::new(),
                    aad: String::new(),
                },
            ));
        }
        let mut dek = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut dek);
        let mut wrap_nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut wrap_nonce);
        let mut content_nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut content_nonce);
        let binding = aad(school_id, owner_id, content_hash);
        let key_id = self.active_key_id();
        let wrapped_cipher = self.seal(&key_id, &wrap_nonce, &binding, &dek)?;
        let grant = EncryptionGrant {
            algorithm: ALGORITHM.to_owned(),
            key_id: key_id.clone(),
            dek_b64: BASE64.encode(dek),
            nonce_b64: BASE64.encode(content_nonce),
            aad: binding.clone(),
        };
        let wrapped = WrappedDek {
            key_id,
            nonce_b64: BASE64.encode(wrap_nonce),
            ciphertext_b64: BASE64.encode(wrapped_cipher),
            aad: binding,
        };
        Ok((grant, wrapped))
    }

    fn open_grant(
        &self,
        wrapped: &WrappedDek,
        school_id: &str,
        owner_id: &str,
        content_hash: &str,
        content_nonce_b64: &str,
    ) -> NetResult<EncryptionGrant> {
        let expected = aad(school_id, owner_id, content_hash);
        if wrapped.aad != expected || wrapped.ciphertext_b64.is_empty() {
            return Err(NetError::Storage);
        }
        let wrap_nonce: [u8; NONCE_LEN] = BASE64
            .decode(&wrapped.nonce_b64)
            .map_err(|_| NetError::Storage)?
            .as_slice()
            .try_into()
            .map_err(|_| NetError::Storage)?;
        let sealed = BASE64
            .decode(&wrapped.ciphertext_b64)
            .map_err(|_| NetError::Storage)?;
        let dek = self.open_sealed(&wrapped.key_id, &wrap_nonce, &expected, &sealed)?;
        let dek: [u8; KEY_LEN] = dek.as_slice().try_into().map_err(|_| NetError::Storage)?;
        Ok(EncryptionGrant {
            algorithm: ALGORITHM.to_owned(),
            key_id: wrapped.key_id.clone(),
            dek_b64: BASE64.encode(dek),
            nonce_b64: content_nonce_b64.to_owned(),
            aad: expected,
        })
    }
}

fn key_id(key: &[u8; KEY_LEN]) -> String {
    hex::encode(Sha256::digest(key))[..16].to_owned()
}

fn write_secret(path: &Path, bytes: &[u8]) -> NetResult<()> {
    let mut file = fs::File::create(path).map_err(|_| NetError::Storage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| NetError::Storage)?;
    }
    file.write_all(bytes).map_err(|_| NetError::Storage)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn ring() -> DriveKeyRing {
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("netdisk-crypto-{}-{seq}", std::process::id()));
        DriveKeyRing::open(dir).unwrap()
    }

    #[test]
    fn grant_round_trip_binds_school_owner_and_hash() {
        let ring = ring();
        let (grant, wrapped) = ring
            .issue_grant("school-1", "teacher-1", &"a".repeat(64), Sensitivity::L3)
            .unwrap();
        assert_eq!(grant.algorithm, ALGORITHM);
        assert_eq!(grant.key_id, wrapped.key_id);
        let opened = ring
            .open_grant(
                &wrapped,
                "school-1",
                "teacher-1",
                &"a".repeat(64),
                &grant.nonce_b64,
            )
            .unwrap();
        assert_eq!(opened.dek_b64, grant.dek_b64);
        assert_eq!(opened.nonce_b64, grant.nonce_b64);
        assert!(ring
            .open_grant(
                &wrapped,
                "school-2",
                "teacher-1",
                &"a".repeat(64),
                &grant.nonce_b64,
            )
            .is_err());
        assert!(ring
            .open_grant(
                &wrapped,
                "school-1",
                "teacher-2",
                &"a".repeat(64),
                &grant.nonce_b64,
            )
            .is_err());
    }

    #[test]
    fn l1_grant_is_empty_and_debug_redacts_dek() {
        let ring = ring();
        let (grant, wrapped) = ring
            .issue_grant("school-1", "teacher-1", &"b".repeat(64), Sensitivity::L1)
            .unwrap();
        assert!(grant.dek_b64.is_empty());
        assert!(wrapped.ciphertext_b64.is_empty());
        let debug = format!("{grant:?}");
        assert!(!debug.contains(&grant.dek_b64) || grant.dek_b64.is_empty());
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn rotation_preserves_ability_to_open_older_grants() {
        let ring = ring();
        let (grant, wrapped) = ring
            .issue_grant("school-1", "teacher-1", &"c".repeat(64), Sensitivity::L4)
            .unwrap();
        let new_id = ring.rotate().unwrap();
        assert_ne!(new_id, wrapped.key_id);
        let opened = ring
            .open_grant(
                &wrapped,
                "school-1",
                "teacher-1",
                &"c".repeat(64),
                &grant.nonce_b64,
            )
            .unwrap();
        assert_eq!(opened.dek_b64, grant.dek_b64);
    }
}
