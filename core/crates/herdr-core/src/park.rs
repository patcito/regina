//! Parked terminal files: a snapshot stream cut into chunks, each compressed
//! (LZ4) then sealed (ChaCha20-Poly1305) with a key this core made at start
//! and keeps only in memory. Scrollback holds secrets; a parked file is
//! useless to anyone else, and to the next core (a handover writes plain
//! `.snap` files the way it always has, a crash leaves the holder's tail).
//!
//! ```text
//! header  "HCPARK\0\x01" | file id (u64 LE)           16 bytes, the AAD
//! chunk*  sealed length (u32 LE) | ciphertext + tag
//! plain   last (u8: 0 or 1) | LZ4 block, size prepended
//! nonce   file id (8 bytes) | chunk index (u32 LE)
//! ```
//!
//! The file id comes from a per-core counter, so no nonce repeats under a
//! key; the index orders chunks and the `last` byte inside the seal makes a
//! cut-short file fail instead of reading as a shorter screen.

use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: &[u8; 8] = b"HCPARK\0\x01";
const HEADER: usize = 16;
/// Plain bytes per chunk: what one read or write holds at a time.
pub const CHUNK: usize = 256 << 10;
/// The most a sealed chunk can take (LZ4's worst case, flag, size, tag).
const MAX_SEALED: usize = CHUNK + CHUNK / 255 + 16 + 1 + 4 + 16;

/// This core's key. Made at start, never written anywhere.
pub struct Vault {
    key: LessSafeKey,
    files: AtomicU64,
}

impl Default for Vault {
    fn default() -> Self {
        let mut key = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut key).expect("system random");
        Vault::with_key(&key)
    }
}

impl Vault {
    fn with_key(key: &[u8; 32]) -> Self {
        let key = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, key).expect("32-byte key"));
        Vault { key, files: AtomicU64::new(0) }
    }

    /// Writes what `fill` streams into `path` (0600, replaced whole); returns its size.
    pub fn seal(&self, path: &Path, fill: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
        let tmp = path.with_extension("tmp");
        let result = (|| {
            let mut sealer = Sealer::new(self, crate::platform::open_state_temp(&tmp)?)?;
            fill(&mut sealer)?;
            let size = sealer.finish()?;
            std::fs::rename(&tmp, path)?;
            Ok(size)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Reads a sealed file back; any tampering, truncation or other key is an error on read.
    pub fn open<'a>(&'a self, path: &Path) -> io::Result<Opener<'a, std::fs::File>> {
        Opener::new(self, std::fs::File::open(path)?)
    }

    fn nonce(id: &[u8], index: u32) -> Nonce {
        let mut n = [0u8; NONCE_LEN];
        n[..8].copy_from_slice(id);
        n[8..].copy_from_slice(&index.to_le_bytes());
        Nonce::assume_unique_for_key(n)
    }
}

struct Sealer<'a, W: Write> {
    vault: &'a Vault,
    out: W,
    header: [u8; HEADER],
    plain: Vec<u8>,
    index: u32,
    size: u64,
}

impl<'a, W: Write> Sealer<'a, W> {
    fn new(vault: &'a Vault, mut out: W) -> io::Result<Self> {
        let mut header = [0u8; HEADER];
        header[..8].copy_from_slice(MAGIC);
        header[8..].copy_from_slice(&vault.files.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        out.write_all(&header)?;
        Ok(Sealer { vault, out, header, plain: Vec::with_capacity(CHUNK), index: 0, size: HEADER as u64 })
    }

    fn chunk(&mut self, last: bool) -> io::Result<()> {
        let mut sealed = vec![last as u8];
        sealed.extend(lz4_flex::block::compress_prepend_size(&self.plain));
        self.plain.clear();
        let nonce = Vault::nonce(&self.header[8..], self.index);
        self.index = self.index.checked_add(1).ok_or_else(|| io::Error::other("parked file too large"))?;
        self.vault
            .key
            .seal_in_place_append_tag(nonce, Aad::from(self.header), &mut sealed)
            .map_err(|_| io::Error::other("seal failed"))?;
        self.out.write_all(&(sealed.len() as u32).to_le_bytes())?;
        self.out.write_all(&sealed)?;
        self.size += 4 + sealed.len() as u64;
        Ok(())
    }

    fn finish(mut self) -> io::Result<u64> {
        self.chunk(true)?;
        self.out.flush()?;
        Ok(self.size)
    }
}

impl<W: Write> Write for Sealer<'_, W> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        let n = buf.len();
        while !buf.is_empty() {
            let take = (CHUNK - self.plain.len()).min(buf.len());
            self.plain.extend_from_slice(&buf[..take]);
            buf = &buf[take..];
            if self.plain.len() == CHUNK {
                self.chunk(false)?;
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The plain stream of a sealed file, one chunk in memory at a time.
pub struct Opener<'a, R: Read> {
    vault: &'a Vault,
    src: R,
    header: [u8; HEADER],
    index: u32,
    plain: Vec<u8>,
    at: usize,
    done: bool,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("parked file {what}"))
}

impl<'a, R: Read> Opener<'a, R> {
    fn new(vault: &'a Vault, mut src: R) -> io::Result<Self> {
        let mut header = [0u8; HEADER];
        src.read_exact(&mut header).map_err(|_| bad("has no header"))?;
        if &header[..8] != MAGIC {
            return Err(bad("is not one"));
        }
        Ok(Opener { vault, src, header, index: 0, plain: Vec::new(), at: 0, done: false })
    }

    fn next_chunk(&mut self) -> io::Result<()> {
        let mut len = [0u8; 4];
        self.src.read_exact(&mut len).map_err(|_| bad("is cut short"))?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_SEALED {
            return Err(bad("is damaged"));
        }
        let mut sealed = vec![0u8; len];
        self.src.read_exact(&mut sealed).map_err(|_| bad("is cut short"))?;
        let nonce = Vault::nonce(&self.header[8..], self.index);
        let plain = self
            .vault
            .key
            .open_in_place(nonce, Aad::from(self.header), &mut sealed)
            .map_err(|_| bad("does not open with this core's key, or was changed"))?;
        let (&last, block) = plain.split_first().ok_or_else(|| bad("is damaged"))?;
        self.plain = lz4_flex::block::decompress_size_prepended(block).map_err(|_| bad("is damaged"))?;
        self.at = 0;
        self.index += 1;
        self.done = last == 1;
        Ok(())
    }
}

impl<R: Read> Read for Opener<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.plain.len() {
            if self.done {
                return Ok(0);
            }
            self.next_chunk()?;
        }
        let n = buf.len().min(self.plain.len() - self.at);
        buf[..n].copy_from_slice(&self.plain[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        let d = crate::test_tmp().join(format!("hc-park-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn secret(n: usize) -> Vec<u8> {
        (0..n).flat_map(|i| format!("password=hunter{i} ").into_bytes()).collect()
    }

    #[test]
    fn a_sealed_file_reads_back_compressed_private_and_never_plain() {
        let (d, vault) = (dir(), Vault::default());
        let path = d.join("t1.park");
        let plain = secret(100_000);
        let size = vault.seal(&path, |w| w.write_all(&plain)).unwrap();
        let file = std::fs::read(&path).unwrap();
        assert_eq!(size, file.len() as u64);
        assert!(file.len() < plain.len() / 3, "compressed: {} of {}", file.len(), plain.len());
        assert!(!file.windows(8).any(|w| w == b"password"), "no plaintext on disk");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let mut back = Vec::new();
        vault.open(&path).unwrap().read_to_end(&mut back).unwrap();
        assert_eq!(back, plain);
        // An empty stream still ends with a sealed last chunk.
        vault.seal(&path, |_| Ok(())).unwrap();
        assert_eq!(vault.open(&path).unwrap().read(&mut [0u8; 8]).unwrap(), 0);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn another_key_a_cut_or_a_changed_byte_fails_instead_of_reading_wrong() {
        let (d, vault) = (dir(), Vault::default());
        let path = d.join("t1.park");
        let plain = secret(60_000); // more than one chunk
        assert!(plain.len() > 2 * CHUNK);
        vault.seal(&path, |w| w.write_all(&plain)).unwrap();
        let file = std::fs::read(&path).unwrap();
        let read = |vault: &Vault, bytes: &[u8]| {
            let mut out = Vec::new();
            Opener::new(vault, bytes)?.read_to_end(&mut out).map(|_| out)
        };
        assert_eq!(read(&vault, &file).unwrap(), plain);
        let other = Vault::default();
        assert!(read(&other, &file).unwrap_err().to_string().contains("key"));
        for cut in [HEADER - 1, HEADER, HEADER + 3, file.len() / 2, file.len() - 1] {
            assert!(read(&vault, &file[..cut]).is_err(), "cut at {cut} of {}", file.len());
        }
        for at in [9, HEADER + 2, HEADER + 40, file.len() - 3] {
            let mut changed = file.clone();
            changed[at] ^= 0x40;
            assert!(read(&vault, &changed).is_err(), "byte {at} changed");
        }
        // Two files under one key never share a nonce, and chunks can't move between them.
        let path2 = d.join("t2.park");
        vault.seal(&path2, |w| w.write_all(&plain)).unwrap();
        let mut spliced = std::fs::read(&path2).unwrap();
        assert_ne!(spliced[8..16], file[8..16]);
        spliced[8..16].copy_from_slice(&file[8..16]);
        assert!(read(&vault, &spliced).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_nothing_behind() {
        let (d, vault) = (dir(), Vault::default());
        let path = d.join("t1.park");
        let err = vault.seal(&path, |w| {
            w.write_all(&secret(50_000))?;
            Err(io::Error::other("disk full"))
        });
        assert!(err.is_err());
        assert!(std::fs::read_dir(&d).unwrap().next().is_none(), "no partial or temp file");
        std::fs::remove_dir_all(d).unwrap();
    }
}
