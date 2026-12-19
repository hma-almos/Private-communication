//! Media files at rest. Each file has its own random key and is stored as a
//! run of fixed-size sealed chunks, so a transfer can stop after any chunk
//! and continue later, and a large file never has to fit in memory.

use crate::crypto;
use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const CHUNK: usize = 64 * 1024;
const SEALED: u64 = (CHUNK + 24 + 16) as u64;

pub struct BlobWriter {
    file: File,
    key: [u8; 32],
    index: u64,
}

fn at(base: u64, index: u64) -> u64 {
    base + index * SEALED
}

impl BlobWriter {
    /// Opens the file for appending after `chunks` complete chunks. Anything
    /// beyond that point (a half-written chunk) is cut off.
    pub fn open(path: &Path, key: [u8; 32], chunks: u64) -> Result<Self> {
        Self::open_at(path, key, chunks, 0)
    }

    /// Like `open`, for chunks that start `base` bytes into the file.
    pub fn open_at(path: &Path, key: [u8; 32], chunks: u64, base: u64) -> Result<Self> {
        let mut file = OpenOptions::new().create(true).write(true).truncate(false).open(path)?;
        file.set_len(at(base, chunks))?;
        file.seek(SeekFrom::End(0))?;
        Ok(BlobWriter { file, key, index: chunks })
    }

    /// Every chunk except the last must be exactly `CHUNK` bytes.
    pub fn write_chunk(&mut self, plain: &[u8]) -> Result<()> {
        if plain.is_empty() || plain.len() > CHUNK {
            bail!("bad chunk size");
        }
        self.file.write_all(&crypto::seal_random(&self.key, &self.index.to_be_bytes(), plain))?;
        self.index += 1;
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        Ok(self.file.sync_data()?)
    }
}

pub struct BlobReader {
    file: File,
    key: [u8; 32],
    base: u64,
}

impl BlobReader {
    pub fn open(path: &Path, key: [u8; 32]) -> Result<Self> {
        Self::open_at(path, key, 0)
    }

    pub fn open_at(path: &Path, key: [u8; 32], base: u64) -> Result<Self> {
        Ok(BlobReader { file: File::open(path)?, key, base })
    }

    /// Returns None past the end of the file.
    pub fn chunk(&mut self, index: u64) -> Result<Option<Vec<u8>>> {
        self.file.seek(SeekFrom::Start(at(self.base, index)))?;
        let mut buf = vec![0u8; SEALED as usize];
        let mut n = 0;
        while n < buf.len() {
            match self.file.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        if n == 0 {
            return Ok(None);
        }
        crypto::open_random(&self.key, &index.to_be_bytes(), &buf[..n])
            .map(Some)
            .map_err(|_| anyhow!("stored file is damaged"))
    }

    /// SHA-256 and length of the whole plaintext.
    pub fn digest(&mut self) -> Result<(String, u64)> {
        let (mut h, mut size, mut i) = (Sha256::new(), 0u64, 0u64);
        while let Some(c) = self.chunk(i)? {
            h.update(&c);
            size += c.len() as u64;
            i += 1;
        }
        Ok((hex::encode(h.finalize()), size))
    }

    pub fn read_all(&mut self, limit: u64) -> Result<Vec<u8>> {
        let (mut out, mut i) = (vec![], 0u64);
        while let Some(c) = self.chunk(i)? {
            out.extend_from_slice(&c);
            if out.len() as u64 > limit {
                bail!("file is too large to open here");
            }
            i += 1;
        }
        Ok(out)
    }

    pub fn export(&mut self, to: &Path) -> Result<()> {
        let mut f = File::create(to)?;
        let mut i = 0u64;
        while let Some(c) = self.chunk(i)? {
            f.write_all(&c)?;
            i += 1;
        }
        Ok(f.sync_all()?)
    }
}

/// Encrypts `source` into a new blob. Returns (sha256 hex, size).
pub fn import(source: &mut dyn Read, to: &Path, key: [u8; 32]) -> Result<(String, u64)> {
    let mut w = BlobWriter::open(to, key, 0)?;
    let (mut h, mut size) = (Sha256::new(), 0u64);
    let mut buf = vec![0u8; CHUNK];
    loop {
        let mut n = 0;
        while n < CHUNK {
            match source.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        size += n as u64;
        w.write_chunk(&buf[..n])?;
        if n < CHUNK {
            break;
        }
    }
    w.sync()?;
    Ok((hex::encode(h.finalize()), size))
}

/// Accepts only small, well-formed PNG, GIF or WebP images. Returns the type.
pub fn check_sticker(b: &[u8]) -> Result<&'static str> {
    const MAX_BYTES: usize = 1024 * 1024;
    const MAX_SIDE: u32 = 1024;
    if b.len() > MAX_BYTES {
        bail!("a sticker can be at most 1 MB");
    }
    let be32 = |o: usize| b.get(o..o + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap()));
    let le16 = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap()) as u32);
    let le24 = |o: usize| b.get(o..o + 3).map(|s| s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16);
    let (mime, w, h) = if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.get(12..16) == Some(b"IHDR") {
        if !b.ends_with(b"IEND\xaeB`\x82") {
            bail!("the PNG image is cut off");
        }
        ("image/png", be32(16), be32(20))
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        if b.last() != Some(&0x3b) {
            bail!("the GIF image is cut off");
        }
        ("image/gif", le16(6), le16(8))
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        let declared = b.get(4..8).map(|s| u32::from_le_bytes(s.try_into().unwrap()) as usize + 8);
        if declared != Some(b.len()) && declared != Some(b.len() + 1) {
            bail!("the WebP image is cut off");
        }
        match b.get(12..16) {
            Some(b"VP8X") => ("image/webp", le24(24).map(|v| v + 1), le24(27).map(|v| v + 1)),
            Some(b"VP8 ") => ("image/webp", le16(26).map(|v| v & 0x3fff), le16(28).map(|v| v & 0x3fff)),
            Some(b"VP8L") => {
                let bits = b.get(21..25).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
                ("image/webp", bits.map(|v| (v & 0x3fff) + 1), bits.map(|v| ((v >> 14) & 0x3fff) + 1))
            }
            _ => bail!("unknown WebP image"),
        }
    } else {
        bail!("stickers must be PNG, GIF or WebP images");
    };
    match (w, h) {
        (Some(w), Some(h)) if (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) => Ok(mime),
        _ => bail!("the sticker image is too large or damaged"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_resume() {
        let path = std::env::temp_dir().join(format!("dchat-blob-{}", hex::encode(crypto::random::<6>())));
        let key = crypto::random();
        let data: Vec<u8> = (0..CHUNK * 3 + 777).map(|i| (i * 7 % 251) as u8).collect();
        let (hash, size) = import(&mut data.as_slice(), &path, key).unwrap();
        assert_eq!(size, data.len() as u64);
        let mut r = BlobReader::open(&path, key).unwrap();
        assert_eq!(r.read_all(u64::MAX).unwrap(), data);
        assert_eq!(r.digest().unwrap().0, hash);
        assert!(r.read_all(1000).is_err());
        // Nothing of the plaintext is on disk.
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(32).any(|w| w == &data[1000..1032]));

        // Cut off mid-chunk, then continue from the last whole chunk.
        let f = OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(SEALED * 2 + 500).unwrap();
        drop(f);
        let mut w = BlobWriter::open(&path, key, 2).unwrap();
        w.write_chunk(&data[CHUNK * 2..CHUNK * 3]).unwrap();
        w.write_chunk(&data[CHUNK * 3..]).unwrap();
        drop(w);
        assert_eq!(BlobReader::open(&path, key).unwrap().digest().unwrap().0, hash);
        // A wrong key or a swapped chunk is detected.
        assert!(BlobReader::open(&path, crypto::random()).unwrap().chunk(0).is_err());
    }

    #[test]
    fn sticker_checks() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&512u32.to_be_bytes());
        png.extend_from_slice(&512u32.to_be_bytes());
        png.extend_from_slice(b"....IEND\xaeB`\x82");
        assert_eq!(check_sticker(&png).unwrap(), "image/png");
        assert!(check_sticker(&png[..png.len() - 3]).is_err()); // cut off
        let mut huge = png.clone();
        huge[16..20].copy_from_slice(&50_000u32.to_be_bytes());
        assert!(check_sticker(&huge).is_err());
        assert!(check_sticker(b"MZ this is a program").is_err());
        assert!(check_sticker(b"").is_err());
        assert!(check_sticker(b"GIF89a").is_err());
        assert!(check_sticker(&vec![0u8; 2 * 1024 * 1024]).is_err());
        assert_eq!(check_sticker(b"GIF89a\x40\x00\x40\x00....\x3b").unwrap(), "image/gif");
    }
}
