//! Vault key handling, AEAD sealing and the recovery code (spec §3.2, §3.3, §3.6, §4).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::SyncError;

pub const FORMAT_V1: u8 = 1;
const NONCE_LEN: usize = 24;
const SEAL_MAGIC: u8 = 0x01;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct KdfParams {
    pub alg: String,
    pub salt_hex: String,
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VaultHeader {
    pub format: u8,
    pub vault_id: String,
    pub kdf: KdfParams,
    pub wrapped_key_hex: String,
    pub key_check_hex: String,
    pub created_at: i64,
}

/// Vault encryption key (VEK). Never derives Debug/Serialize.
#[derive(Clone)]
pub struct VaultKey([u8; 32]);

impl VaultKey {
    fn from_bytes(b: [u8; 32]) -> Self {
        VaultKey(b)
    }
    pub(crate) fn raw(&self) -> &[u8; 32] {
        &self.0
    }
    /// Public accessor for examples/tests that need to compare two unlocked keys.
    pub fn raw_for_test(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for VaultKey {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn rand_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

fn new_uuid_v7() -> String {
    uuid::Uuid::now_v7().to_string()
}

pub fn derive_kek(pass: &str, kdf: &KdfParams) -> Result<[u8; 32], SyncError> {
    if kdf.alg != "argon2id" {
        return Err(SyncError::Vault(format!("unsupported kdf: {}", kdf.alg)));
    }
    let salt = hex::decode(&kdf.salt_hex).map_err(|_| SyncError::Vault("bad salt".into()))?;
    let params = argon2::Params::new(kdf.m_kib, kdf.t, kdf.p, Some(32))
        .map_err(|e| SyncError::Vault(format!("bad kdf params: {e}")))?;
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = [0u8; 32];
    argon
        .hash_password_into(pass.as_bytes(), &salt, &mut out)
        .map_err(|e| SyncError::Vault(format!("kdf failed: {e}")))?;
    Ok(out)
}

fn seal_with(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    let nonce = rand_bytes::<NONCE_LEN>();
    let cipher = XChaCha20Poly1305::new(key.into());
    let ct = cipher
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad })
        .expect("AEAD encrypt cannot fail for valid key/nonce sizes");
    let mut out = Vec::with_capacity(1 + NONCE_LEN + ct.len());
    out.push(SEAL_MAGIC);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    out
}

fn open_with(key: &[u8; 32], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, SyncError> {
    if sealed.len() < 1 + NONCE_LEN + 16 || sealed[0] != SEAL_MAGIC {
        return Err(SyncError::DecryptFailed);
    }
    let nonce = &sealed[1..1 + NONCE_LEN];
    let ct = &sealed[1 + NONCE_LEN..];
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| SyncError::DecryptFailed)
}

pub fn seal(key: &VaultKey, aad: &[u8], plain: &[u8]) -> Vec<u8> {
    seal_with(key.raw(), aad, plain)
}

pub fn open(key: &VaultKey, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, SyncError> {
    open_with(key.raw(), aad, sealed)
}

pub fn manifest_aad(vault_id: &str, sync_id: &str) -> Vec<u8> {
    format!("manifest-v1:{vault_id}:{sync_id}").into_bytes()
}

pub fn blob_aad(vault_id: &str, sync_id: &str, plain_sha_hex: &str) -> Vec<u8> {
    format!("blob-v1:{vault_id}:{sync_id}:{plain_sha_hex}").into_bytes()
}

fn vault_key_aad(vault_id: &str) -> Vec<u8> {
    format!("vault-key-v1:{vault_id}").into_bytes()
}

fn key_check_aad(vault_id: &str) -> Vec<u8> {
    format!("key-check-v1:{vault_id}").into_bytes()
}

const KEY_CHECK_PLAIN: &[u8] = b"apple-notes-sync";

fn wrap_key(pass: &str, vault_id: &str, vek: &VaultKey) -> Result<(KdfParams, Vec<u8>), SyncError> {
    let salt = rand_bytes::<16>();
    let kdf = KdfParams {
        alg: "argon2id".into(),
        salt_hex: hex::encode(salt),
        m_kib: 65536,
        t: 3,
        p: 1,
    };
    let kek = derive_kek(pass, &kdf)?;
    let wrapped = seal_with(&kek, &vault_key_aad(vault_id), &vek.0);
    Ok((kdf, wrapped))
}

fn key_check(vault_id: &str, vek: &VaultKey) -> Vec<u8> {
    seal_with(vek.raw(), &key_check_aad(vault_id), KEY_CHECK_PLAIN)
}

fn verify_key_check(hdr: &VaultHeader, vek: &VaultKey) -> bool {
    let sealed = match hex::decode(&hdr.key_check_hex) {
        Ok(s) => s,
        Err(_) => return false,
    };
    match open_with(vek.raw(), &key_check_aad(&hdr.vault_id), &sealed) {
        Ok(p) => p == KEY_CHECK_PLAIN,
        Err(_) => false,
    }
}

/// Verify that `vek` unwraps the key check stored in `hdr` (used after unlocking with a
/// recovery code, where there is no passphrase to test).
pub fn verify_vault_key(hdr: &VaultHeader, vek: &VaultKey) -> bool {
    hdr.format == FORMAT_V1 && verify_key_check(hdr, vek)
}

pub fn create_vault(pass: &str) -> Result<(VaultHeader, VaultKey), SyncError> {
    let vault_id = new_uuid_v7();
    let vek = VaultKey::from_bytes(rand_bytes::<32>());
    let (kdf, wrapped) = wrap_key(pass, &vault_id, &vek)?;
    let check = key_check(&vault_id, &vek);
    let hdr = VaultHeader {
        format: FORMAT_V1,
        vault_id,
        kdf,
        wrapped_key_hex: hex::encode(wrapped),
        key_check_hex: hex::encode(check),
        created_at: chrono::Utc::now().timestamp(),
    };
    Ok((hdr, vek))
}

pub fn unwrap_vault_key(pass: &str, hdr: &VaultHeader) -> Result<VaultKey, SyncError> {
    if hdr.format != FORMAT_V1 {
        return Err(SyncError::UnsupportedFormat(format!("vault format {}", hdr.format)));
    }
    let kek = derive_kek(pass, &hdr.kdf)?;
    let wrapped = hex::decode(&hdr.wrapped_key_hex).map_err(|_| SyncError::Vault("bad wrapped key".into()))?;
    let vek_bytes = open_with(&kek, &vault_key_aad(&hdr.vault_id), &wrapped)
        .map_err(|_| SyncError::WrongPassphrase)?;
    if vek_bytes.len() != 32 {
        return Err(SyncError::Vault("bad vault key length".into()));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&vek_bytes);
    let vek = VaultKey::from_bytes(arr);
    if !verify_key_check(hdr, &vek) {
        return Err(SyncError::WrongPassphrase);
    }
    Ok(vek)
}

pub fn rewrap_vault(pass_old: &str, pass_new: &str, hdr: &VaultHeader) -> Result<VaultHeader, SyncError> {
    let vek = unwrap_vault_key(pass_old, hdr)?;
    let (kdf, wrapped) = wrap_key(pass_new, &hdr.vault_id, &vek)?;
    Ok(VaultHeader {
        format: hdr.format,
        vault_id: hdr.vault_id.clone(),
        kdf,
        wrapped_key_hex: hex::encode(wrapped),
        key_check_hex: hex::encode(key_check(&hdr.vault_id, &vek)),
        created_at: hdr.created_at,
    })
}

/// Encrypt one blob. Returns (blob_key_hex, ciphertext_bytes, plain_sha_hex).
pub fn encrypt_blob(vk: &VaultKey, vault_id: &str, sync_id: &str, plain: &[u8]) -> (String, Vec<u8>, String) {
    let plain_sha = sha256_hex(plain);
    let aad = blob_aad(vault_id, sync_id, &plain_sha);
    let ct = seal(vk, &aad, plain);
    let key = sha256_hex(&ct);
    (key, ct, plain_sha)
}

pub fn decrypt_blob(
    vk: &VaultKey,
    vault_id: &str,
    sync_id: &str,
    plain_sha_hex: &str,
    sealed: &[u8],
) -> Result<Vec<u8>, SyncError> {
    let aad = blob_aad(vault_id, sync_id, plain_sha_hex);
    let plain = open(vk, &aad, sealed).map_err(|_| SyncError::CorruptBlob("decrypt failed".into()))?;
    if sha256_hex(&plain) != plain_sha_hex {
        return Err(SyncError::CorruptBlob("plain sha mismatch".into()));
    }
    Ok(plain)
}

/* ── recovery code (Crockford Base32, 52 data chars + 4 check chars) ── */

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn crockford_char(bits: u8) -> char {
    CROCKFORD[bits as usize] as char
}

fn crockford_val(c: char) -> Option<u8> {
    let c = c.to_ascii_uppercase();
    let c = match c {
        'I' | 'L' => '1',
        'O' => '0',
        _ => c,
    };
    CROCKFORD.iter().position(|&b| b as char == c).map(|i| i as u8)
}

fn encode_b32(bytes: &[u8]) -> String {
    let total_bits = bytes.len() * 8;
    let nchars = total_bits.div_ceil(5);
    let mut out = String::with_capacity(nchars);
    for i in 0..nchars {
        let mut v = 0u8;
        for j in 0..5 {
            let bit_idx = i * 5 + j;
            let bit = if bit_idx < total_bits {
                (bytes[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1
            } else {
                0
            };
            v = (v << 1) | bit;
        }
        out.push(crockford_char(v));
    }
    out
}

fn decode_b32(s: &str, out_len: usize) -> Result<Vec<u8>, SyncError> {
    let chars: Vec<char> = s.chars().collect();
    let expected_chars = (out_len * 8).div_ceil(5);
    if chars.len() != expected_chars {
        return Err(SyncError::RecoveryCodeError);
    }
    let total_bits = out_len * 8;
    let mut out = vec![0u8; out_len];
    for (i, &c) in chars.iter().enumerate() {
        let v = crockford_val(c).ok_or(SyncError::RecoveryCodeError)?;
        for j in 0..5 {
            let bit = (v >> (4 - j)) & 1;
            let bit_idx = i * 5 + j;
            if bit_idx < total_bits {
                if bit == 1 {
                    out[bit_idx / 8] |= 1 << (7 - (bit_idx % 8));
                }
            } else if bit != 0 {
                // Padding bits must be zero.
                return Err(SyncError::RecoveryCodeError);
            }
        }
    }
    Ok(out)
}

fn recovery_check(vek: &VaultKey) -> String {
    let mut h = Sha256::new();
    h.update(b"apple-notes-recovery-check-v1");
    h.update(vek.raw());
    let digest = h.finalize();
    let mut out = String::with_capacity(4);
    for i in 0..4 {
        let mut v = 0u8;
        for j in 0..5 {
            let bit_idx = i * 5 + j;
            let bit = (digest[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1;
            v = (v << 1) | bit;
        }
        out.push(crockford_char(v));
    }
    out
}

/// Recovery code: 52 Crockford Base32 chars (VEK) + 4 check chars, grouped in 4s.
pub fn recovery_code(vk: &VaultKey) -> String {
    let data = encode_b32(vk.raw());
    let chk = recovery_check(vk);
    let full = format!("{data}{chk}");
    full.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("-")
}

pub fn vek_from_recovery(code: &str) -> Result<VaultKey, SyncError> {
    let clean: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if clean.chars().count() != 56 {
        return Err(SyncError::RecoveryCodeError);
    }
    let (data, chk) = clean.split_at(52);
    let bytes = decode_b32(data, 32).map_err(|_| SyncError::RecoveryCodeError)?;
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    let vk = VaultKey::from_bytes(arr);
    if recovery_check(&vk).to_ascii_uppercase() != chk {
        return Err(SyncError::RecoveryCodeError);
    }
    Ok(vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_roundtrip_and_wrong_passphrase() {
        let (hdr, vek) = create_vault("correct horse battery staple").unwrap();
        assert_eq!(hdr.format, 1);
        let vek2 = unwrap_vault_key("correct horse battery staple", &hdr).unwrap();
        assert_eq!(vek.raw(), vek2.raw());
        assert!(matches!(unwrap_vault_key("wrong", &hdr), Err(SyncError::WrongPassphrase)));
    }

    #[test]
    fn rewrap_changes_salt_keeps_key() {
        let (hdr, vek) = create_vault("pass1").unwrap();
        let hdr2 = rewrap_vault("pass1", "pass2", &hdr).unwrap();
        assert_ne!(hdr.kdf.salt_hex, hdr2.kdf.salt_hex);
        let vek2 = unwrap_vault_key("pass2", &hdr2).unwrap();
        assert_eq!(vek.raw(), vek2.raw());
        assert!(unwrap_vault_key("pass1", &hdr2).is_err());
    }

    #[test]
    fn seal_tamper_and_aad_binding() {
        let (_, vk) = create_vault("p").unwrap();
        let aad = manifest_aad("v1", "s1");
        let mut ct = seal(&vk, &aad, b"hello");
        assert_eq!(open(&vk, &aad, &ct).unwrap(), b"hello");
        assert!(open(&vk, &manifest_aad("v1", "s2"), &ct).is_err());
        let last = ct.len() - 1;
        ct[last] ^= 1;
        assert!(open(&vk, &aad, &ct).is_err());
    }

    #[test]
    fn blob_roundtrip_and_cross_sync_rejected() {
        let (_, vk) = create_vault("p").unwrap();
        let (key, ct, sha) = encrypt_blob(&vk, "vault", "sync-a", b"note body");
        assert_eq!(key, sha256_hex(&ct));
        assert_eq!(decrypt_blob(&vk, "vault", "sync-a", &sha, &ct).unwrap(), b"note body");
        assert!(decrypt_blob(&vk, "vault", "sync-b", &sha, &ct).is_err());
        assert!(decrypt_blob(&vk, "vault", "sync-a", &sha256_hex(b"other"), &ct).is_err());
    }

    #[test]
    fn recovery_code_roundtrip() {
        let (_, vk) = create_vault("p").unwrap();
        let code = recovery_code(&vk);
        assert_eq!(code.chars().filter(|c| *c != '-').count(), 56);
        let vk2 = vek_from_recovery(&code).unwrap();
        assert_eq!(vk.raw(), vk2.raw());
        // lower-case and spaces accepted
        let messy = format!("  {} ", code.to_lowercase().replace('-', " "));
        assert!(vek_from_recovery(&messy).is_ok());
        // tamper a char
        let mut bad: Vec<char> = code.chars().collect();
        bad[0] = if bad[0] == '0' { '1' } else { '0' };
        let bad: String = bad.into_iter().collect();
        assert!(matches!(vek_from_recovery(&bad), Err(SyncError::RecoveryCodeError)));
        assert!(vek_from_recovery("too-short").is_err());
    }

    #[test]
    fn base32_roundtrip_padding() {
        for len in [0usize, 1, 2, 3, 16, 32, 33] {
            let data: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37)).collect();
            let enc = encode_b32(&data);
            let dec = decode_b32(&enc, len).unwrap();
            assert_eq!(dec, data);
        }
    }
}
