//! Authenticated session storage; Android supplies a Keystore-wrapped data key.
use parking_lot::Mutex;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Weak},
};

use crate::collections::{HashMap, HashMapExt};
use mono_proto_session::Error;
use zeroize::Zeroizing;

/// Encrypted session v1 tag. Non-ASCII so plaintext JSON never matches.
pub const MAGIC: &[u8] = &[0xC3, 0xA7, 0x5E, 0x01];
pub const LEGACY_MAGIC: &[u8] = b"MONORE_SESSION\x01";
const BRANDED_MAGIC: &[u8] = b"MONOGRAM_SESSION\x01";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
pub const GCM_TAG_LEN: usize = 16;
pub const ENCRYPTED_HEADER_LEN: usize = MAGIC.len() + SALT_LEN + NONCE_LEN;
pub type SessionKey = Zeroizing<[u8; 32]>;
static KEYS: LazyLock<Mutex<HashMap<PathBuf, Weak<SessionKey>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn error() -> Error {
    Error::Persistence("session encryption validation failed".into())
}

pub fn register(path: &Path, bytes: &[u8]) -> Result<Arc<SessionKey>, Error> {
    let key = Zeroizing::new(<[u8; 32]>::try_from(bytes).map_err(|_| error())?);
    let mut keys = KEYS.lock();
    keys.retain(|_, key| key.strong_count() != 0);
    if let Some(existing) = keys.get(path).and_then(Weak::upgrade) {
        if existing.as_ref().as_ref() != key.as_ref() {
            return Err(error());
        }
        return Ok(existing);
    }
    let key = Arc::new(key);
    keys.insert(path.to_owned(), Arc::downgrade(&key));
    Ok(key)
}

pub fn key_for(path: &Path) -> Option<Arc<SessionKey>> {
    KEYS.lock().get(path).and_then(Weak::upgrade)
}

pub fn is_encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC) || bytes.starts_with(BRANDED_MAGIC) || bytes.starts_with(LEGACY_MAGIC)
}

pub fn header(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(MAGIC) {
        let aad_len = MAGIC.len() + SALT_LEN;
        (bytes.len() >= aad_len + NONCE_LEN + GCM_TAG_LEN).then_some(aad_len)
    } else if bytes.starts_with(BRANDED_MAGIC) {
        (bytes.len() >= BRANDED_MAGIC.len() + NONCE_LEN + GCM_TAG_LEN)
            .then_some(BRANDED_MAGIC.len())
    } else if bytes.starts_with(LEGACY_MAGIC) {
        (bytes.len() >= LEGACY_MAGIC.len() + NONCE_LEN + GCM_TAG_LEN).then_some(LEGACY_MAGIC.len())
    } else {
        None
    }
}

pub fn encrypt(bytes: &[u8], key: &SessionKey) -> Result<Vec<u8>, Error> {
    let mut result = Vec::with_capacity(ENCRYPTED_HEADER_LEN + bytes.len() + GCM_TAG_LEN);
    result.resize(ENCRYPTED_HEADER_LEN, 0);
    result.extend_from_slice(bytes);
    encrypt_prefixed_in_place(&mut result, key)?;
    Ok(result)
}

/// Seal plaintext stored after `ENCRYPTED_HEADER_LEN` leading bytes in `buf`
/// directly in place and append the 16-byte AES-256-GCM tag.
pub fn encrypt_prefixed_in_place(buf: &mut Vec<u8>, key: &SessionKey) -> Result<(), Error> {
    if buf.len() < ENCRYPTED_HEADER_LEN {
        return Err(error());
    }
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_ref()).map_err(|_| error())?;
    let cipher = LessSafeKey::new(unbound);
    let mut header_bytes = [0_u8; ENCRYPTED_HEADER_LEN];
    header_bytes[..MAGIC.len()].copy_from_slice(MAGIC);
    mono_proto_crypto::fill_random(&mut header_bytes[MAGIC.len()..]).map_err(|_| error())?;
    buf[..ENCRYPTED_HEADER_LEN].copy_from_slice(&header_bytes);
    let aad_len = MAGIC.len() + SALT_LEN;
    let nonce_bytes: [u8; NONCE_LEN] = header_bytes[aad_len..]
        .try_into()
        .map_err(|_| error())?;
    let tag = cipher
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(&header_bytes[..aad_len]),
            &mut buf[ENCRYPTED_HEADER_LEN..],
        )
        .map_err(|_| error())?;
    buf.extend_from_slice(tag.as_ref());
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub fn encrypt_legacy(bytes: &[u8], key: &SessionKey) -> Result<Vec<u8>, Error> {
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_ref()).map_err(|_| error())?;
    let cipher = LessSafeKey::new(unbound);
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    mono_proto_crypto::fill_random(&mut nonce_bytes).map_err(|_| error())?;
    let mut result = Vec::with_capacity(LEGACY_MAGIC.len() + NONCE_LEN + bytes.len() + GCM_TAG_LEN);
    result.extend_from_slice(LEGACY_MAGIC);
    result.extend_from_slice(&nonce_bytes);
    result.extend_from_slice(bytes);
    let pt_start = LEGACY_MAGIC.len() + NONCE_LEN;
    let tag = cipher
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(LEGACY_MAGIC),
            &mut result[pt_start..],
        )
        .map_err(|_| error())?;
    result.extend_from_slice(tag.as_ref());
    Ok(result)
}

/// Authenticate and decrypt an encrypted session buffer in place, returning the
/// `(start, len)` slice bounds of the plaintext inside `buf`.
pub fn decrypt_in_place(buf: &mut [u8], key: &SessionKey) -> Result<(usize, usize), Error> {
    let aad_len = header(buf).ok_or_else(error)?;
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_ref()).map_err(|_| error())?;
    let cipher = LessSafeKey::new(unbound);
    let mut aad = [0_u8; 32];
    if aad_len > aad.len() {
        return Err(error());
    }
    aad[..aad_len].copy_from_slice(&buf[..aad_len]);
    let nonce_bytes: [u8; NONCE_LEN] = buf[aad_len..aad_len + NONCE_LEN]
        .try_into()
        .map_err(|_| error())?;
    let ct_start = aad_len + NONCE_LEN;
    let plaintext = cipher
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(&aad[..aad_len]),
            &mut buf[ct_start..],
        )
        .map_err(|_| error())?;
    Ok((ct_start, plaintext.len()))
}

pub fn decrypt(bytes: &[u8], key: &SessionKey) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut buf = Zeroizing::new(bytes.to_vec());
    let (start, len) = decrypt_in_place(&mut buf, key)?;
    buf.copy_within(start..start + len, 0);
    buf.truncate(len);
    Ok(buf)
}
