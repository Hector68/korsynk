//! KOReader document identity.
//!
//! The reader identifies a document either by the partial MD5 of its bytes (KOReader's
//! `partialMD5`) or, in its default "match by filename" mode, by the MD5 of the filename.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use md5::{Digest, Md5};

/// `1024 << (2 * i)` for `i = -1..=10`; LuaJIT's negative shift overflows to 0, which is what
/// KOReader actually uses for the first offset.
const OFFSETS: [u64; 12] = [
    0,
    1_024,
    4_096,
    16_384,
    65_536,
    262_144,
    1_048_576,
    4_194_304,
    16_777_216,
    67_108_864,
    268_435_456,
    1_073_741_824,
];

const CHUNK: u64 = 1_024;

pub fn partial_md5(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut hasher = Md5::new();
    let mut buffer = [0u8; CHUNK as usize];

    for offset in OFFSETS {
        if offset >= size {
            continue;
        }
        file.seek(SeekFrom::Start(offset))?;
        let wanted = CHUNK.min(size - offset) as usize;
        let read = file.read(&mut buffer[..wanted])?;
        hasher.update(&buffer[..read]);
    }

    Ok(hex(hasher.finalize().as_slice()))
}

pub fn filename_md5(filename: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(filename.as_bytes());

    hex(hasher.finalize().as_slice())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_the_filename() {
        assert_eq!(
            filename_md5("book.epub"),
            "03053ffc045564439ff7f2cabb3b58c5"
        );
    }
}
