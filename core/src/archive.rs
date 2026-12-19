//! A whole account in one encrypted file: the storage key, the database and
//! every media file. Used for two things:
//!
//!  * a backup, where the file key comes from a long recovery phrase, and
//!  * moving to a new device, where a random file key travels over the
//!    encrypted link between the two devices.
//!
//! File layout: "DCBK2", 16 bytes of salt, then sealed 64 KB chunks (the same
//! format as media files). A wrong key fails on the first chunk and reveals
//! nothing.

use crate::blob::{BlobReader, BlobWriter, CHUNK};
use crate::crypto;
use crate::store::Store;
use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

const MAGIC: &[u8; 5] = b"DCBK2"; // 2: records are tied to their rows
pub const HEADER: u64 = 5 + 16;
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"; // no I, L, O, U
const GROUPS: usize = 10;

/// A new recovery phrase: ten groups of five characters, 250 bits.
pub fn new_phrase() -> String {
    let raw: [u8; GROUPS * 5] = crypto::random();
    raw.chunks(5)
        .map(|g| g.iter().map(|b| ALPHABET[(b & 31) as usize] as char).collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// Upper case, look-alike letters mapped, separators dropped.
fn normalise(phrase: &str) -> Result<String> {
    let s: String = phrase
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    if s.len() != GROUPS * 5 || !s.bytes().all(|b| ALPHABET.contains(&b)) {
        bail!("the recovery phrase should be ten groups of five letters and digits");
    }
    Ok(s)
}

pub fn phrase_key(phrase: &str, salt: &[u8; 16]) -> Result<[u8; 32]> {
    crypto::argon2id(&normalise(phrase)?, salt)
}

pub fn read_salt(file: &Path) -> Result<[u8; 16]> {
    let mut h = [0u8; HEADER as usize];
    File::open(file).context("could not open the backup file")?.read_exact(&mut h).map_err(|_| anyhow!("this is not a backup file"))?;
    if &h[..5] != MAGIC {
        bail!("this is not a backup file");
    }
    Ok(h[5..].try_into().unwrap())
}

struct ChunkSink {
    w: BlobWriter,
    buf: Vec<u8>,
}

impl ChunkSink {
    fn put(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let n = (CHUNK - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.buf.len() == CHUNK {
                self.w.write_chunk(&self.buf)?;
                self.buf.clear();
            }
        }
        Ok(())
    }

    fn entry(&mut self, kind: u8, name: &str, len: u64, from: &mut dyn Read) -> Result<()> {
        self.put(&[kind, name.len() as u8])?;
        self.put(name.as_bytes())?;
        self.put(&len.to_be_bytes())?;
        let mut left = len;
        let mut buf = vec![0u8; CHUNK];
        while left > 0 {
            let want = (left as usize).min(CHUNK);
            from.read_exact(&mut buf[..want])?;
            self.put(&buf[..want])?;
            left -= want as u64;
        }
        Ok(())
    }
}

/// Writes the account in `store` to `out`, sealed with `key`.
pub fn export(store: &Store, out: &Path, key: [u8; 32], salt: [u8; 16]) -> Result<()> {
    let _ = std::fs::remove_file(out);
    let mut f = File::create(out).context("could not create the file")?;
    f.write_all(MAGIC)?;
    f.write_all(&salt)?;
    drop(f);
    let mut sink = ChunkSink { w: BlobWriter::open_at(out, key, 0, HEADER)?, buf: Vec::with_capacity(CHUNK) };

    sink.entry(1, "", 32, &mut store.master_key().as_slice())?;
    // A consistent copy of the database, taken while the app keeps running.
    // It stays in the app's own folder, never next to the backup file.
    let snap = store.dir().join("snapshot.tmp");
    let _ = std::fs::remove_file(&snap);
    let result = (|| {
        store.snapshot(&snap)?;
        let len = std::fs::metadata(&snap)?.len();
        sink.entry(2, "", len, &mut File::open(&snap)?)?;
        for blob in std::fs::read_dir(store.blob_path(""))? {
            let blob = blob?;
            let name = blob.file_name().to_string_lossy().into_owned();
            if name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
                sink.entry(3, &name, blob.metadata()?.len(), &mut File::open(blob.path())?)?;
            }
        }
        sink.put(&[0, 0])?;
        if !sink.buf.is_empty() {
            let last = std::mem::take(&mut sink.buf);
            sink.w.write_chunk(&last)?;
        }
        sink.w.sync()
    })();
    let _ = std::fs::remove_file(&snap);
    if result.is_err() {
        let _ = std::fs::remove_file(out);
    }
    result
}

struct ChunkSource {
    r: BlobReader,
    index: u64,
    buf: Vec<u8>,
    at: usize,
}

impl ChunkSource {
    fn take(&mut self, out: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < out.len() {
            if self.at == self.buf.len() {
                self.buf = self.r.chunk(self.index)?.context("the file ends too early")?;
                self.index += 1;
                self.at = 0;
            }
            let n = (self.buf.len() - self.at).min(out.len() - done);
            out[done..done + n].copy_from_slice(&self.buf[self.at..self.at + n]);
            self.at += n;
            done += n;
        }
        Ok(())
    }
}

/// Unpacks an account into the empty folder `dir`, with its storage key
/// wrapped for this device. The caller then gives it a new identity.
pub fn import(file: &Path, key: [u8; 32], dir: &Path, device_secret: &[u8]) -> Result<()> {
    if Store::exists(dir) {
        bail!("there is already an account on this device");
    }
    read_salt(file)?;
    let mut src = ChunkSource { r: BlobReader::open_at(file, key, HEADER)?, index: 0, buf: vec![], at: 0 };
    // The first chunk tells a wrong key apart from a damaged file.
    let mut head = [0u8; 2];
    src.take(&mut head).map_err(|_| anyhow!("wrong recovery phrase"))?;
    std::fs::create_dir_all(dir.join("blobs"))?;
    let result = (|| {
        let mut master = None;
        let mut have_db = false;
        loop {
            let (kind, name_len) = (head[0], head[1] as usize);
            if kind == 0 {
                break;
            }
            let mut name = vec![0u8; name_len];
            src.take(&mut name)?;
            let name = String::from_utf8(name)?;
            let mut len = [0u8; 8];
            src.take(&mut len)?;
            let mut left = u64::from_be_bytes(len);
            let target = match kind {
                1 if left == 32 => None,
                2 => Some(dir.join("data.db")),
                // Names are checked so nothing can be written outside the folder.
                3 if name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()) => Some(dir.join("blobs").join(&name)),
                _ => bail!("the file is damaged"),
            };
            let mut out = target.as_ref().map(File::create).transpose()?;
            let mut buf = vec![0u8; CHUNK];
            let mut small = vec![];
            while left > 0 {
                let want = (left as usize).min(CHUNK);
                src.take(&mut buf[..want])?;
                match &mut out {
                    Some(f) => f.write_all(&buf[..want])?,
                    None => small.extend_from_slice(&buf[..want]),
                }
                left -= want as u64;
            }
            if kind == 1 {
                master = Some(<[u8; 32]>::try_from(small.as_slice()).map_err(|_| anyhow!("the file is damaged"))?);
            }
            have_db |= kind == 2;
            src.take(&mut head)?;
        }
        let master = master.filter(|_| have_db).context("the file is incomplete")?;
        Store::adopt(dir, device_secret, &master)
    })();
    if result.is_err() {
        let _ = Store::wipe(dir);
    }
    result
}
