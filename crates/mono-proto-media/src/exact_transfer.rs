use crate::bounded_writer::BoundedWriter;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

pub fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

pub fn sha256_file_hex(path: &Path) -> io::Result<String> {
    let digest = sha256_file(path)?;
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

/// Stage an exact-length photo without replacing an existing destination.
/// The caller supplies an authorized source; this function grants no access.
/// `read` receives the byte offset and exact number of bytes required.
pub fn transfer_exact(
    destination: &Path,
    total: u64,
    cap: u64,
    chunk_size: usize,
    read: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
    cancelled: impl FnMut() -> bool,
) -> io::Result<()> {
    transfer_exact_with_validator(destination, total, cap, chunk_size, read, cancelled, || {
        Ok(())
    })
}

/// Like [`transfer_exact`], but calls `validate` after syncing the staged file.
/// A validation error or cancellation prevents publication.
pub fn transfer_exact_with_validator(
    destination: &Path,
    total: u64,
    cap: u64,
    chunk_size: usize,
    mut read: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
    mut cancelled: impl FnMut() -> bool,
    validate: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let mut check = || {
        if cancelled() {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transfer cancelled",
            ))
        } else {
            Ok(())
        }
    };
    check()?;
    if chunk_size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "zero chunk size",
        ));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut writer = BoundedWriter::new(temp.as_file_mut(), total, cap)?;
    let mut offset = 0;
    while offset < total {
        check()?;
        let count = (total - offset).min(chunk_size as u64) as usize;
        let bytes = read(offset, count)?;
        check()?;
        if bytes.len() != count {
            let kind = if bytes.len() < count {
                io::ErrorKind::UnexpectedEof
            } else {
                io::ErrorKind::InvalidData
            };
            return Err(io::Error::new(kind, "unexpected chunk length"));
        }
        writer.write_chunk(&bytes)?;
        offset += count as u64;
    }
    writer.finish()?.sync_all()?;
    check()?;
    validate()?;
    check()?;
    temp.persist_noclobber(destination)?;
    Ok(())
}
