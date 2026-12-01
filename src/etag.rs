//! UFile ETag calculation.
//!
//! UFile does **not** use the S3 MD5-based ETag. It hashes a file in 4 MiB
//! blocks, concatenates the per-block SHA1 digests, hashes that digest list
//! once more, and prefixes the 4-byte little-endian block count:
//!
//! `base64url(LE32(block_count) || SHA1(block_digests...))`.
//!
//! For files of at most one block the inner value is simply `SHA1(file)`.
//! Empty files therefore produce a hash with `block_count = 0`.

use std::io::{self, Read};
use std::path::Path;

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine;
use sha1::{Digest, Sha1};

/// ETag block size used by UFile: 4 MiB.
pub const BLOCK_SIZE: usize = 4 * 1024 * 1024;

/// Compute the UFile ETag of an in-memory buffer.
pub fn etag_bytes(data: &[u8]) -> String {
    let block_count = data.len().div_ceil(BLOCK_SIZE);
    if block_count <= 1 {
        finish(block_count, Sha1::digest(data))
    } else {
        let mut outer = Sha1::new();
        for block in data.chunks(BLOCK_SIZE) {
            outer.update(Sha1::digest(block));
        }
        finish(block_count, outer.finalize())
    }
}

/// Compute the UFile ETag of a file.
pub fn etag_file(path: impl AsRef<Path>) -> io::Result<String> {
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    etag_reader(file, size)
}

/// Compute the UFile ETag from a reader of known length.
///
/// `size` must be the exact number of bytes the reader will yield.
pub fn etag_reader<R: Read>(mut reader: R, size: u64) -> io::Result<String> {
    let block_count = usize::try_from(size.div_ceil(BLOCK_SIZE as u64))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file too large"))?;

    if block_count <= 1 {
        let mut hasher = Sha1::new();
        copy_into(&mut reader, &mut hasher)?;
        return Ok(finish(block_count, hasher.finalize()));
    }

    let mut outer = Sha1::new();
    let mut buffer = vec![0u8; BLOCK_SIZE];
    for _ in 0..block_count {
        let read = read_full(&mut reader, &mut buffer)?;
        let mut inner = Sha1::new();
        inner.update(&buffer[..read]);
        outer.update(inner.finalize());
    }
    Ok(finish(block_count, outer.finalize()))
}

fn finish(block_count: usize, inner: impl AsRef<[u8]>) -> String {
    let count = u32::try_from(block_count).unwrap_or(u32::MAX);
    let mut raw = Vec::with_capacity(4 + inner.as_ref().len());
    raw.extend_from_slice(&count.to_le_bytes());
    raw.extend_from_slice(inner.as_ref());
    URL_SAFE.encode(raw)
}

fn copy_into<R: Read>(reader: &mut R, hasher: &mut Sha1) -> io::Result<()> {
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        hasher.update(&buffer[..read]);
    }
}

fn read_full<R: Read>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = reader.read(&mut buffer[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_etag_matches_reference() {
        assert_eq!(etag_bytes(b""), "AAAAANo5o-5ea0sNMlW_75VgGJCv2AcJ");
    }

    #[test]
    fn single_block_etag_matches_reference() {
        assert_eq!(
            etag_bytes(b"hello world"),
            "AQAAACqubDXJT8-0FdvpX0CLnOke6Ebt"
        );
    }

    #[test]
    fn exactly_one_block_is_hashed_directly() {
        let data = vec![0u8; BLOCK_SIZE];
        assert_eq!(etag_bytes(&data), "AQAAACvMvS848VwT631aif2dhfWV4jvD");
    }

    #[test]
    fn multi_block_etag_matches_reference() {
        let data = vec![0u8; BLOCK_SIZE + 1];
        assert_eq!(etag_bytes(&data), "AgAAABCFgki5yzon0rjN9uJusf6qtsF6");
    }

    #[test]
    fn streaming_and_in_memory_agree() {
        let data = vec![0xa5u8; BLOCK_SIZE + 123];
        let streamed = etag_reader(&data[..], data.len() as u64).unwrap();
        assert_eq!(streamed, etag_bytes(&data));
    }
}
