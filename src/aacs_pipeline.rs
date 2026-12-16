//! Local database lookup and read-only AACS stream filter. See MECHANICS.md.
use crate::vfs::{DirEntry, DiscFs, ReadSeek};
use aes::{
    cipher::{block_padding::NoPadding, BlockDecryptMut, BlockEncrypt, KeyInit, KeyIvInit},
    Aes128,
};
use sha1::{Digest, Sha1};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

const UNIT: usize = 6144;
const HEADER: usize = 16;
const PACKET: usize = 192;
const IV: [u8; 16] = [
    0x0b, 0xa0, 0xf8, 0xdd, 0xfe, 0xa6, 0x1f, 0xb3, 0xd8, 0xdf, 0x9f, 0x56, 0x6a, 0x05, 0x0f, 0x78,
];
const MAX_DB: u64 = 256 * 1024 * 1024;
const MAX_ROW: u64 = 256 * 1024;
const MAX_ID_FILE: u64 = 4 * 1024 * 1024;
type Keys = Zeroizing<Vec<[u8; 16]>>;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

pub fn database(path: &str) -> Option<PathBuf> {
    let p = Path::new(path.trim());
    if p.is_file() {
        return Some(p.to_owned());
    }
    if !p.is_dir() {
        return None;
    }
    [
        "keydb.cfg",
        "KEYDB.cfg",
        "keydb_eng.cfg",
        "keydb_eng/keydb.cfg",
    ]
    .into_iter()
    .map(|name| p.join(name))
    .find(|p| p.is_file())
}

// Exact IDs take precedence. Collect bounded local candidates only for a complete volume label.
fn lookup(reader: impl Read, id: &[u8], label: &str) -> io::Result<(Keys, bool)> {
    let mut alternatives = Zeroizing::new(Vec::new());
    let mut overflow = false;
    let label = label.trim().as_bytes();
    let allow_label = (4..=128).contains(&label.len())
        && label.is_ascii()
        && !label
            .iter()
            .any(|b| b.is_ascii_control() || matches!(b, b'|' | b';'));
    let mut input = BufReader::with_capacity(128 * 1024, reader.take(MAX_DB + 1));
    let mut line = Zeroizing::new(Vec::new());
    let mut keys = Zeroizing::new(Vec::new());
    let expected = hex::encode(id);
    let mut total = 0;
    let mut matched = false;
    loop {
        line.zeroize();
        let n = input
            .by_ref()
            .take(MAX_ROW + 1)
            .read_until(b'\n', &mut line)? as u64;
        if n == 0 {
            break;
        }
        total += n;
        if total > MAX_DB || n > MAX_ROW {
            return Err(invalid("Key database or line exceeds the size limit."));
        }
        let row = line
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(&line)
            .trim_ascii();
        let Some(eq) = row.iter().position(|&b| b == b'=') else {
            continue;
        };
        let (lhs, body) = row.split_at(eq);
        let lhs = lhs.trim_ascii();
        if lhs.len() != 42
            || !lhs[..2].eq_ignore_ascii_case(b"0x")
            || !lhs[2..].iter().all(u8::is_ascii_hexdigit)
        {
            continue;
        }
        let exact = lhs[2..].eq_ignore_ascii_case(expected.as_bytes());
        let keys = if exact {
            matched = true;
            &mut keys
        } else {
            if !allow_label || overflow || !keys.is_empty() {
                continue;
            }
            let name = body[1..]
                .split(|b| matches!(b, b'|' | b';'))
                .next()
                .unwrap_or_default()
                .trim_ascii();
            if !name
                .get(..label.len())
                .is_some_and(|n| n.eq_ignore_ascii_case(label))
            {
                continue;
            }
            let suffix = &name[label.len()..];
            if !(suffix.is_empty() || (suffix.starts_with(b" (") && suffix.ends_with(b")"))) {
                continue;
            }
            &mut alternatives
        };
        let mut in_units = false;
        for field in body
            .split(|b| *b == b';')
            .next()
            .unwrap_or_default()
            .split(|b| *b == b'|')
            .skip(1)
        {
            let field = field.trim_ascii();
            if field.len() == 1 {
                in_units = field.eq_ignore_ascii_case(b"U");
                continue;
            }
            if !in_units {
                continue;
            }
            for v in field.split(|b| b.is_ascii_whitespace() || *b == b',') {
                let value = v.rsplit(|b| *b == b'-').next().unwrap_or_default();
                if value.len() != 34 || !value[..2].eq_ignore_ascii_case(b"0x") {
                    continue;
                }
                let mut key = Zeroizing::new([0; 16]);
                if hex::decode_to_slice(&value[2..], &mut key[..]).is_ok() && !keys.contains(&*key)
                {
                    if !exact && keys.len() >= 64 {
                        overflow = true;
                        continue;
                    }
                    if keys.len() >= 256 {
                        return Err(invalid("Too many unit keys for one disc."));
                    }
                    keys.push(*key);
                }
            }
        }
    }
    if keys.is_empty() && !overflow && !alternatives.is_empty() {
        return Ok((alternatives, false));
    }
    if keys.is_empty() {
        return Err(invalid(if matched {
            "This disc entry has no usable unit keys."
        } else {
            "This database has no entry for this edition of the disc."
        }));
    }
    Ok((keys, true))
}

// A volume name alone never establishes identity. Require two different protected
// units from the largest clip to pass all packet checks with the same candidate.
fn verify_label(fs: &dyn DiscFs, candidates: Keys) -> io::Result<Keys> {
    let fail = || invalid("No verified match for this disc edition in the selected database.");
    let clip = fs
        .list("BDMV/STREAM")?
        .into_iter()
        .filter(|e| {
            !e.is_dir
                && e.name.len() == 10
                && e.name.as_bytes()[..5].iter().all(u8::is_ascii_digit)
                && e.name.as_bytes()[5..].eq_ignore_ascii_case(b".m2ts")
        })
        .max_by_key(|e| e.size)
        .ok_or_else(fail)?;
    let mut f = fs.open(&format!("BDMV/STREAM/{}", clip.name))?;
    let mut count = 0;
    let mut first = None;
    let mut preferred = 0;
    let mut raw = [0; UNIT];
    let mut clear = Zeroizing::new([0; UNIT]);
    for _ in 0..(clip.size / UNIT as u64).min(32) {
        f.read_exact(&mut raw)?;
        if packets_ok(&raw) {
            continue;
        }
        if first.as_ref() == Some(&raw) {
            continue;
        }
        let mut current = preferred;
        decode(&raw, &mut *clear, &candidates, &mut current).map_err(|_| fail())?;
        if count == 0 {
            first = Some(raw);
            preferred = current;
            count = 1;
        } else if current == preferred {
            return Ok(Zeroizing::new(vec![candidates[preferred]]));
        } else {
            return Err(fail());
        }
    }
    Err(fail())
}

fn disc_keys(fs: &dyn DiscFs, path: &str) -> io::Result<(Keys, bool)> {
    let db =
        database(path).ok_or_else(|| invalid("Choose a database file in Settings › Disc keys."))?;
    let file = std::fs::File::open(db)?;
    if file.metadata()?.len() > MAX_DB {
        return Err(invalid("Key database is larger than 256 MiB."));
    }
    // SHA-1 is the database's disc identifier, never an authenticity check.
    let data = ["AACS/Unit_Key_RO.inf", "AACS/DUPLICATE/Unit_Key_RO.inf"]
        .into_iter()
        .find_map(|name| {
            fs.read_all(name, MAX_ID_FILE + 1)
                .ok()
                .filter(|v| !v.is_empty() && v.len() as u64 <= MAX_ID_FILE)
        })
        .ok_or_else(|| invalid("Cannot read the disc identifier. Check the disc and drive."))?;
    let (keys, exact) = lookup(file, &Sha1::digest(data), &fs.label())?;
    if exact {
        Ok((keys, true))
    } else {
        Ok((verify_label(fs, keys)?, false))
    }
}

pub(crate) fn packets_ok(data: &[u8]) -> bool {
    data.len().is_multiple_of(PACKET)
        && data
            .as_chunks::<PACKET>()
            .0
            .iter()
            .all(|p| p[4] == 0x47 && p[7] & 0xc0 == 0)
}

fn body_key(header: &[u8], unit_key: &[u8; 16]) -> Zeroizing<[u8; 16]> {
    let mut key = Zeroizing::new([0; 16]);
    key.copy_from_slice(header);
    Aes128::new(unit_key.into()).encrypt_block((&mut *key).into());
    for (b, h) in key.iter_mut().zip(header) {
        *b ^= h;
    }
    key
}

fn decode(
    input: &[u8],
    out: &mut [u8],
    keys: &[[u8; 16]],
    preferred: &mut usize,
) -> io::Result<()> {
    if packets_ok(input) {
        out.copy_from_slice(input);
        return Ok(());
    }
    if input.len() != UNIT || input[0] & 0xc0 == 0 || input[4] != 0x47 {
        return Err(invalid("Incomplete or damaged Blu-ray video unit."));
    }
    out[..HEADER].copy_from_slice(&input[..HEADER]);
    for step in 0..keys.len() {
        let index = (*preferred + step) % keys.len();
        let key = body_key(&input[..HEADER], &keys[index]);
        cbc::Decryptor::<Aes128>::new((&*key).into(), (&IV).into())
            .decrypt_padded_b2b_mut::<NoPadding>(&input[HEADER..], &mut out[HEADER..])
            .map_err(|_| invalid("Invalid encrypted block length."))?;
        if packets_ok(out) {
            for p in out.as_chunks_mut::<PACKET>().0 {
                p[0] &= 0x3f;
            }
            *preferred = index;
            return Ok(());
        }
    }
    Err(invalid(
        "Video did not decrypt. Check the database, drive support and disc condition.",
    ))
}

struct Stream {
    inner: BufReader<Box<dyn ReadSeek>>,
    keys: Arc<Keys>,
    preferred: usize,
    len: u64,
    pos: u64,
    cached: Option<u64>,
    clear: Box<[u8; UNIT]>,
}

impl Stream {
    fn new(mut inner: Box<dyn ReadSeek>, keys: Arc<Keys>) -> io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        inner.rewind()?;
        Ok(Self {
            inner: BufReader::with_capacity(64 * UNIT, inner),
            keys,
            preferred: 0,
            len,
            pos: 0,
            cached: None,
            clear: Box::new([0; UNIT]),
        })
    }
    fn fill(&mut self, base: u64) -> io::Result<()> {
        if self.cached == Some(base) {
            return Ok(());
        }
        if self.cached.and_then(|start| start.checked_add(UNIT as u64)) != Some(base) {
            self.inner.seek(SeekFrom::Start(base))?;
        }
        self.cached = None;
        let n = (self.len - base).min(UNIT as u64) as usize;
        let mut raw = [0; UNIT];
        self.inner.read_exact(&mut raw[..n])?;
        decode(
            &raw[..n],
            &mut self.clear[..n],
            &self.keys,
            &mut self.preferred,
        )?;
        self.cached = Some(base);
        Ok(())
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut written = 0;
        while written < buf.len() && self.pos < self.len {
            let offset = (self.pos % UNIT as u64) as usize;
            if let Err(e) = self.fill(self.pos - offset as u64) {
                // A read may return valid earlier units, never bytes of the failed one.
                return if written == 0 { Err(e) } else { Ok(written) };
            }
            let n = (buf.len() - written)
                .min(UNIT - offset)
                .min((self.len - self.pos).min(UNIT as u64) as usize);
            buf[written..written + n].copy_from_slice(&self.clear[offset..offset + n]);
            written += n;
            self.pos += n as u64;
        }
        Ok(written)
    }
}
impl Seek for Stream {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid stream position"))?;
        Ok(self.pos)
    }
}

struct DecryptFs {
    base: Arc<dyn DiscFs>,
    keys: Arc<Keys>,
}

impl DiscFs for DecryptFs {
    fn decrypted(&self) -> bool {
        !self.keys.is_empty()
    }
    fn label(&self) -> String {
        self.base.label()
    }
    fn describe(&self) -> String {
        self.base.describe()
    }
    fn list(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        self.base.list(path)
    }
    fn open(&self, path: &str) -> io::Result<Box<dyn ReadSeek>> {
        let file = self.base.open(path)?;
        let ext = path.rsplit('.').next().unwrap_or_default();
        if ["m2ts", "mts", "ssif"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
        {
            return Ok(Box::new(Stream::new(file, self.keys.clone())?));
        }
        Ok(file)
    }
}

pub fn open(base: Arc<dyn DiscFs>, path: &str, log: &mut dyn FnMut(String)) -> Arc<dyn DiscFs> {
    if !base.exists("AACS") {
        return base;
    }
    let keys = match disc_keys(base.as_ref(), path) {
        Ok((keys, exact)) => {
            log(if exact {
                "Found matching disc keys. Checking video packets…"
            } else {
                "Disc ID differs. Verified a local volume-label match against protected video."
            }
            .into());
            keys
        }
        Err(e) => {
            log(format!("Disc keys unavailable. {e}"));
            Zeroizing::new(Vec::new())
        }
    };
    // Even without keys, require clear packets for every video read.
    Arc::new(DecryptFs {
        base,
        keys: Arc::new(keys),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;
    use std::io::Cursor;

    const TEST_KEY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    fn fixture() -> (Vec<u8>, Vec<u8>) {
        let mut clear = vec![0; UNIT];
        for p in clear.as_chunks_mut::<PACKET>().0 {
            p[0] = 0xc0;
            p[4] = 0x47;
            p[7] = 0x10;
        }
        let key = body_key(&clear[..HEADER], &TEST_KEY);
        let mut encrypted = clear.clone();
        cbc::Encryptor::<Aes128>::new((&*key).into(), (&IV).into())
            .encrypt_padded_mut::<NoPadding>(&mut encrypted[HEADER..], UNIT - HEADER)
            .unwrap();
        // Independent .NET AES-ECB and AES-CBC calculation on this synthetic packet sequence.
        assert_eq!(
            hex::encode(Sha1::digest(&encrypted[HEADER..])),
            "7c8ca31ef0dc9228cd325b24cf4e865755e03baf"
        );
        for p in clear.as_chunks_mut::<PACKET>().0 {
            p[0] = 0;
        }
        (encrypted, clear)
    }

    #[test]
    fn disc_id_extraction_works() {
        assert_eq!(
            hex::encode(Sha1::digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_ne!(Sha1::digest(b"abc"), Sha1::digest(b"abc\0"));
    }

    #[test]
    fn keydb_lookup_and_title_key_derivation() {
        let id = Sha1::digest(b"synthetic");
        let db = format!(
            "\u{feff}0X{} = Test | M | 0x{} | U | 1-0x{} | 2-0x{} ; ignore\n",
            hex::encode_upper(id),
            "aa".repeat(16),
            "00".repeat(16),
            hex::encode(TEST_KEY)
        );
        let (keys, exact) = lookup(db.as_bytes(), &id, "").unwrap();
        assert!(exact);
        assert_eq!(&**keys, &[[0; 16], TEST_KEY]);
        assert!(lookup(db.as_bytes(), &[0; 20], "").is_err());
        assert!(lookup(db.split("| U").next().unwrap().as_bytes(), &id, "").is_err());
        assert!(lookup(&vec![b' '; MAX_ROW as usize + 1][..], &id, "").is_err());
    }

    #[test]
    fn label_requires_distinct_valid_protected_units() {
        let db = format!(
            "0x{} = DEMO_A (Title) | U | 1-0x{}\n0x{} = DEMO_A | U | 1-0x{}",
            "01".repeat(20),
            "ff".repeat(16),
            "02".repeat(20),
            hex::encode(TEST_KEY)
        );
        assert!(lookup(db.as_bytes(), &[0; 20], "DEMO").is_err());
        let (_, exact) = lookup(db.as_bytes(), &[2; 20], "DEMO_A").unwrap();
        assert!(exact);
        let candidates = || {
            let (keys, exact) = lookup(db.as_bytes(), &[0; 20], "demo_a").unwrap();
            assert!(!exact);
            keys
        };
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("BDMV/STREAM")).unwrap();
        let fs = crate::vfs::OsFs::new(root, "DEMO_A".into());
        let (raw, plain) = fixture();
        let path = root.join("BDMV/STREAM/00001.m2ts");
        for data in [
            [plain.clone(), plain].concat(),
            [raw.clone(), raw.clone()].concat(),
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(verify_label(&fs, candidates()).is_err());
        }
        let mut second = raw.clone();
        second[UNIT - 1] ^= 1;
        std::fs::write(path, [raw, second].concat()).unwrap();
        assert!(verify_label(&fs, Zeroizing::new(vec![[0; 16]])).is_err());
        assert_eq!(verify_label(&fs, candidates()).unwrap().len(), 1);
    }
    #[test]
    fn unit_round_trip() {
        let (cipher, plain) = fixture();
        let mut out = vec![0; UNIT];
        let mut preferred = 0;
        assert!(decode(&cipher, &mut out, &[[3; 16]], &mut preferred).is_err());
        decode(&cipher, &mut out, &[[3; 16], TEST_KEY], &mut preferred).unwrap();
        assert_eq!(preferred, 1);
        assert_eq!(out, plain);
        decode(&plain, &mut out, &[], &mut preferred).unwrap();
        assert_eq!(out, plain);
    }

    #[test]
    fn seeks_and_eof_preserve_packet_boundaries() {
        let (cipher, mut plain) = fixture();
        let mut middle = plain.clone();
        middle[90] = 15;
        let data = [cipher.clone(), middle.clone(), cipher].concat();
        let mut reader = Stream::new(
            Box::new(Cursor::new(data)),
            Arc::new(Zeroizing::new(vec![TEST_KEY])),
        )
        .unwrap();
        plain = [plain.clone(), middle, plain].concat();
        let mut out = vec![0; plain.len()];
        for chunk in out.chunks_mut(737) {
            reader.read_exact(chunk).unwrap();
        }
        assert_eq!(out, plain);
        assert_eq!(reader.read(&mut out).unwrap(), 0);
        reader.seek(SeekFrom::End(-17)).unwrap();
        assert_eq!(reader.read(&mut out).unwrap(), 17);
        assert_eq!(&out[..17], &plain[plain.len() - 17..]);
        reader.seek(SeekFrom::Start(UNIT as u64 - 3)).unwrap();
        reader.read_exact(&mut out[..200]).unwrap();
        assert_eq!(&out[..200], &plain[UNIT - 3..UNIT + 197]);
        assert!(reader.seek(SeekFrom::Current(-99999)).is_err());
    }

    #[test]
    fn damaged_unit_never_escapes_even_after_a_successful_read() {
        let (mut cipher, plain) = fixture();
        cipher[196] ^= 1;
        let data = [plain.clone(), cipher].concat();
        let mut reader = Stream::new(
            Box::new(Cursor::new(data)),
            Arc::new(Zeroizing::new(vec![TEST_KEY])),
        )
        .unwrap();
        let mut buf = vec![2; UNIT * 2];
        assert_eq!(reader.read(&mut buf).unwrap(), UNIT);
        assert_eq!(buf[..UNIT], plain);
        assert!(buf[UNIT..].iter().all(|b| *b == 2));
        assert!(reader.read(&mut buf).is_err());
        reader.rewind().unwrap();
        reader.read_exact(&mut buf[..UNIT]).unwrap();
        assert_eq!(buf[..UNIT], plain);
    }

    #[test]
    fn protected_backup_preserves_metadata_and_reopens_clear_video() {
        use crate::{bd, rip, vfs};
        use std::{
            fs,
            sync::{atomic::AtomicBool, mpsc},
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("protected-test-{}", std::process::id()));
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        fs::create_dir(&root).unwrap();
        let src = root.join("source");
        let dst = root.join("backup");
        fs::create_dir_all(src.join("AACS")).unwrap();
        fs::create_dir_all(src.join("BDMV/STREAM")).unwrap();
        let (cipher, plain) = fixture();
        let video = "BDMV/STREAM/00001.m2ts";
        fs::write(src.join(video), cipher).unwrap();
        fs::write(src.join("AACS/Unit_Key_RO.inf"), b"synthetic").unwrap();
        fs::write(
            root.join("keydb.cfg"),
            format!(
                "0x{} = Test | U | 1-0x{}",
                hex::encode(Sha1::digest(b"synthetic")),
                hex::encode(TEST_KEY)
            ),
        )
        .unwrap();
        let base = Arc::new(vfs::OsFs::new(&src, String::new()));
        let locked = open(base.clone(), "", &mut |_| {});
        assert!(bd::check_protection(&*locked, "BDMV", Some(video)).locked);
        let fs = open(base, root.to_str().unwrap(), &mut |_| {});
        let protection = bd::check_protection(&*fs, "BDMV", Some(video));
        assert!(!protection.locked);
        let disc = bd::Disc {
            menu_titles: Vec::new(),
            embedded_title: false,
            cover: None,
            fs,
            protection,
            kind: bd::DiscKind::UltraHd,
            label: String::new(),
            titles: Vec::new(),
            skipped: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        rip::backup_disc(
            &disc,
            &dst,
            &rip::RipOptions {
                retry_count: 0,
                buffer_bytes: 117,
                ..Default::default()
            },
            &AtomicBool::new(false),
            &tx,
            &|| {},
        );
        assert!(matches!(
            rx.try_iter().last(),
            Some(rip::Event::Finished {
                saved: 2,
                failed: 0,
                cancelled: false
            })
        ));
        assert_eq!(fs::read(dst.join(video)).unwrap(), plain);
        assert_eq!(
            fs::read(dst.join("AACS_backup/Unit_Key_RO.inf")).unwrap(),
            b"synthetic"
        );
        assert!(!bd::stream_is_locked(&vfs::OsFs::new(&dst, String::new()), video).unwrap());
        for (folder, meta) in [(&src, "AACS"), (&dst, "AACS_backup")] {
            fs::remove_file(folder.join(video)).unwrap();
            fs::remove_file(folder.join(meta).join("Unit_Key_RO.inf")).unwrap();
            for d in ["BDMV/STREAM", "BDMV", meta] {
                fs::remove_dir(folder.join(d)).unwrap();
            }
            fs::remove_dir(folder).unwrap();
        }
        fs::remove_file(root.join("keydb.cfg")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
