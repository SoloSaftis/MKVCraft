//! Desktop-only, user-confirmed database installation. Never extract archive paths.
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, String>;
const LIMIT: usize = 256 * 1024 * 1024;
pub const LANGS: &[(&str, &str)] = &[
    ("eng", "English"),
    ("nor", "Norwegian"),
    ("cat", "Catalan"),
    ("dan", "Danish"),
    ("nld", "Dutch"),
    ("fin", "Finnish"),
    ("fra", "French"),
    ("deu", "German"),
    ("ita", "Italian"),
    ("jpn", "Japanese"),
    ("kor", "Korean"),
    ("por", "Portuguese"),
    ("spa", "Spanish"),
    ("swe", "Swedish"),
    ("ces", "Czech"),
    ("rus", "Russian"),
];

#[derive(Clone)]
pub struct Target {
    pub file: PathBuf,
    pub code: &'static str,
    root: Option<PathBuf>,
}

pub fn target(path: &str, choice: usize) -> Result<Target> {
    if let Some(file) = crate::aacs_pipeline::database(path) {
        if let Some(dir) = file.parent() {
            if let Some(base) = dir.parent().filter(|p| p.ends_with("Databases")) {
                let root = base.parent().ok_or("Missing collection folder")?;
                if root.join("Library.json").exists()
                    || root.join("Originals").exists()
                    || root.ends_with("Disc Keys")
                {
                    let &(code, _) = LANGS
                        .iter()
                        .find(|(_, lang)| dir.ends_with(lang))
                        .ok_or("Unknown collection language.")?;
                    if !file.ends_with("keydb.cfg") || !root.is_absolute() {
                        return Err("Choose the indexed keydb.cfg file.".into());
                    }
                    return Ok(Target {
                        code,
                        root: Some(root.into()),
                        file,
                    });
                }
            }
        }
    }
    let &(code, lang) = LANGS.get(choice).ok_or("Select a language.")?;
    let file = crate::settings::settings_path()
        .ok_or("No settings directory.")?
        .with_file_name("Downloads")
        .join(lang)
        .join("keydb.cfg");
    Ok(Target {
        code,
        file,
        root: None,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Library {
    schema: u32,
    algorithm: String,
    records: Vec<Entry>,
    reference_only: Record,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    language: String,
    code: String,
    database: Record,
    original: Archive,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    path: String,
    bytes: usize,
    sha256: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    path: String,
    bytes: usize,
    sha256: String,
    created_utc: Option<String>,
    disc_rows: Option<usize>,
}
fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn regular(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        if let Ok(meta) = p.symlink_metadata() {
            if meta.is_symlink() {
                return Err("Linked update paths are unsupported.".into());
            }
            #[cfg(windows)]
            if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
                return Err("Reparse point in update path.".into());
            }
        }
    }
    Ok(())
}
fn read(path: &Path, max: usize) -> Result<Vec<u8>> {
    regular(path)?;
    if !path.is_file() {
        return Err("Missing database or inventory file.".into());
    }
    let mut b = vec![];
    fs::File::open(path)
        .and_then(|f| f.take(max as u64 + 1).read_to_end(&mut b))
        .map_err(|_| "Cannot read local collection.")?;
    if b.len() > max {
        return Err("Local file too large.".into());
    }
    Ok(b)
}
fn unpack(zip: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip)).map_err(|_| "Invalid ZIP.")?;
    if archive.len() != 1 {
        return Err("Expected a single database.".into());
    }
    let file = archive.by_index(0).map_err(|_| "Unreadable ZIP entry.")?;
    let size = file.size();
    if file.name_raw() != b"keydb.cfg"
        || !file.is_file()
        || file.is_symlink()
        || size > LIMIT as u64
    {
        return Err("Unexpected ZIP entry.".into());
    }
    let mut b = vec![];
    file.take(size + 1)
        .read_to_end(&mut b)
        .map_err(|_| "ZIP integrity check failed.")?;
    if b.len() as u64 != size {
        return Err("Incomplete database.".into());
    }
    Ok(b)
}
fn date(b: &[u8]) -> Result<NaiveDateTime> {
    super::updates::local_date(&String::from_utf8_lossy(&b[..b.len().min(2048)]))
        .ok_or("Missing database creation date.".into())
}
fn rows(b: &[u8]) -> Result<usize> {
    let mut count = 0;
    for line in b.split_inclusive(|&c| c == b'\n') {
        if line.len() > 262144 || line.contains(&0) {
            return Err("Invalid database line.".into());
        }
        let s = line
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(line)
            .trim_ascii_start();
        if s.len() > 42
            && s[..2].eq_ignore_ascii_case(b"0x")
            && s[2..42].iter().all(u8::is_ascii_hexdigit)
            && s[42..].trim_ascii_start().starts_with(b"=")
        {
            count += 1
        }
    }
    if count == 0 {
        return Err("No database records found.".into());
    }
    Ok(count)
}
fn write(path: &Path, data: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())
        .map_err(|_| "Cannot stage update.")?;
    tmp.write_all(data)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "Cannot save update.")?;
    tmp.persist(path)
        .map_err(|_| "Cannot replace file. Close other database users.")?;
    Ok(())
}
fn commit(dir: &Path, code: &str, files: Vec<(PathBuf, Vec<u8>, Vec<u8>)>) -> Result<()> {
    // Keep durable originals for recovery even if power is lost between renames.
    let recovery = dir.join("Recovery");
    regular(&recovery)?;
    fs::create_dir_all(&recovery).map_err(|_| "Cannot create recovery directory.")?;
    regular(&recovery)?;
    let backup = tempfile::Builder::new()
        .prefix(&format!("{code}-"))
        .tempdir_in(&recovery)
        .map_err(|_| "Cannot create backup.")?;
    for (p, old, _) in &files {
        // Empty old bytes mark a new file. Indexed inputs cannot be empty.
        if old.is_empty() {
            if p.try_exists().map_err(|_| "Cannot check new file.")? {
                return Err("Destination appeared during update.".into());
            }
            continue;
        }
        write(&backup.path().join(p.file_name().unwrap()), old)?;
        if read(p, LIMIT)? != *old {
            return Err("Collection changed during update.".into());
        }
    }
    let backup = backup.keep();
    for (i, (p, _, new)) in files.iter().enumerate() {
        let replaced = write(p, new);
        let written = i + usize::from(replaced.is_ok());
        let verify = replaced.and_then(|_| {
            if read(p, LIMIT)? == *new {
                Ok(())
            } else {
                Err("Read-back mismatch.".into())
            }
        });
        if let Err(e) = verify {
            let mut restored = true;
            for (path, old, _) in files[..written].iter().rev() {
                restored &= if old.is_empty() {
                    fs::remove_file(path).is_ok()
                } else {
                    write(path, old).is_ok()
                };
            }
            return Err(format!(
                "{e} Rollback completed: {restored}. Backup in {}",
                backup.display()
            ));
        }
    }
    // A failed write keeps the recovery set. Remove only our own files after verification.
    for (p, old, _) in &files {
        if !old.is_empty() {
            fs::remove_file(backup.join(p.file_name().unwrap()))
                .map_err(|_| "Update verified. Could not clear temporary recovery files.")?;
        }
    }
    fs::remove_dir(&backup).map_err(|_| "Update verified. Check the recovery directory.")?;
    let _ = fs::remove_dir(recovery);
    Ok(())
}

impl Target {
    pub fn language(&self) -> &'static str {
        LANGS.iter().find(|(code, _)| *code == self.code).unwrap().1
    }
    pub fn managed(&self) -> bool {
        self.root.is_some()
    }
    pub fn collection(&self) -> PathBuf {
        self.root
            .clone()
            .unwrap_or_else(|| self.file.parent().unwrap().parent().unwrap().to_owned())
    }
    pub fn editions(&self) -> Vec<Self> {
        let mut base = self.collection();
        if self.managed() {
            base.push("Databases");
        }
        LANGS
            .iter()
            .map(|&(code, name)| Self {
                file: base.join(name).join("keydb.cfg"),
                code,
                root: self.root.clone(),
            })
            .collect()
    }
    fn url(&self) -> String {
        format!("{}export/keydb_{}.zip", super::updates::DB_URL, self.code)
    }
    fn local(&self) -> Result<NaiveDateTime> {
        regular(&self.file)?;
        let mut bytes = Vec::new();
        fs::File::open(&self.file)
            .and_then(|f| f.take(2048).read_to_end(&mut bytes))
            .map_err(|_| "Cannot read database header.")?;
        date(&bytes)
    }
    pub fn remote(&self, agent: &ureq::Agent) -> Result<NaiveDateTime> {
        let response = agent
            .head(self.url())
            .call()
            .map_err(|_| "Metadata request failed.")?;
        if response.status().as_u16() != 200 {
            return Err("Metadata unavailable.".into());
        }
        let stamp = response
            .headers()
            .get("Last-Modified")
            .and_then(|v| v.to_str().ok())
            .ok_or("Missing archive date.")?;
        chrono::DateTime::parse_from_rfc2822(stamp)
            .map(|v| v.naive_utc())
            .map_err(|_| "Unexpected archive date.".into())
    }
    // The publisher packs each ZIP several seconds after generating the database.
    // Compare the verified archive timestamp instead of repeatedly offering that same ZIP.
    fn receipt(&self) -> PathBuf {
        self.root
            .as_deref()
            .unwrap_or(self.file.parent().unwrap())
            .join("UpdateState")
            .join(format!("{}.verified", self.code))
    }
    fn current(&self, old: NaiveDateTime, stamp: NaiveDateTime) -> bool {
        if stamp <= old {
            return true;
        }
        let Ok(state) = read(&self.receipt(), 256) else {
            return false;
        };
        let prefix = format!("{stamp}\n");
        state.starts_with(prefix.as_bytes())
            && read(&self.file, LIMIT)
                .is_ok_and(|data| state == format!("{prefix}{}\n", hash(&data)).as_bytes())
    }
    fn remember(&self, stamp: NaiveDateTime, digest: &str) -> Result<()> {
        let file = self.receipt();
        regular(&file)?;
        fs::create_dir_all(file.parent().unwrap())
            .map_err(|_| "Cannot create update state directory.")?;
        regular(&file)?;
        write(&file, format!("{stamp}\n{digest}\n").as_bytes())
    }
    pub fn status(&self, remote: Result<NaiveDateTime>) -> String {
        match (self.file.is_file(), remote) {
            (_, Err(_)) => "Check failed".into(),
            (false, Ok(_)) => "Available to install".into(),
            (true, Ok(date)) => match self.local() {
                Ok(old) if !self.current(old, date) => format!("Newer archive • {}", date.date()),
                Ok(_) => "Current".into(),
                Err(_) => "Local date unknown".into(),
            },
        }
    }
    pub fn download(&self, agent: &ureq::Agent) -> Result<bool> {
        let remote = self.remote(agent).ok();
        if self.file.is_file() {
            let old = self.local()?;
            if remote.is_some_and(|stamp| self.current(old, stamp)) {
                return Ok(false);
            }
        }
        let zip = super::updates::fetch(&self.url(), 64 * 1024 * 1024)?;
        let data = unpack(&zip)?;
        let digest = hash(&data);
        let changed = self.install_data(zip, data)?;
        if let Some(stamp) = remote {
            if hash(&read(&self.file, LIMIT)?) == digest {
                self.remember(stamp, &digest)?;
            }
        }
        Ok(changed)
    }
    #[cfg(test)]
    fn install(&self, zip: Vec<u8>) -> Result<bool> {
        let data = unpack(&zip)?;
        self.install_data(zip, data)
    }
    fn install_data(&self, zip: Vec<u8>, data: Vec<u8>) -> Result<bool> {
        let stamp = date(&data)?;
        let count = rows(&data)?;
        if count < 1000 {
            return Err("The database looks incomplete.".into());
        }
        let dir = self.root.as_deref().unwrap_or(self.file.parent().unwrap());
        regular(&self.file)?;
        fs::create_dir_all(dir).map_err(|_| "Cannot create download folder.")?;
        regular(&dir.join(".update-lock"))?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".update-lock"))
            .map_err(|_| "Cannot open update lock.")?;
        lock.try_lock().map_err(|_| "Another update is running.")?;
        let adding = !self
            .file
            .try_exists()
            .map_err(|_| "Cannot check destination.")?;
        let old = if adding {
            Vec::new()
        } else {
            read(&self.file, LIMIT)?
        };
        if !adding {
            if date(&old)? >= stamp {
                return Ok(false);
            }
            if count < rows(&old)? * 9 / 10 {
                return Err("Too many missing records. Existing database kept.".into());
            }
        }
        let Some(root) = &self.root else {
            if adding {
                write(&self.file, &data)?;
            } else {
                commit(dir, self.code, vec![(self.file.clone(), old, data)])?;
            }
            return Ok(true);
        };
        let index = root.join("Library.json");
        let sums = root.join("SHA256SUMS");
        let json = read(&index, 1024 * 1024)?;
        let manifest = read(&sums, 1024 * 1024)?;
        let mut lib: Library =
            serde_json::from_slice(&json).map_err(|_| "Invalid collection index.")?;
        if lib.schema != 1 || lib.algorithm != "SHA-256" {
            return Err("Unknown inventory format.".into());
        }
        let rel = format!("Originals/keydb_{}.zip", self.code);
        let arch = root.join(&rel);
        regular(&arch)?;
        let mut lines =
            String::from_utf8(manifest.clone()).map_err(|_| "Invalid checksum list.")?;
        if adding {
            if lib.records.iter().any(|r| r.code == self.code)
                || arch.try_exists().map_err(|_| "Cannot check archive.")?
            {
                return Err("Incomplete indexed language. Restore it from backup first.".into());
            }
            let name = self.language();
            let path = format!("Databases/{name}/keydb.cfg");
            let marker = lines
                .find("  Reference/")
                .ok_or("Missing reference checksum.")?;
            let at = lines[..marker].rfind('\n').map_or(0, |pos| pos + 1);
            lines.insert_str(
                at,
                &format!("{}  {path}\n{}  {rel}\n", hash(&[]), hash(&[])),
            );
            lib.records.push(Entry {
                code: self.code.into(),
                language: name.into(),
                database: Record {
                    path,
                    sha256: hash(&[]),
                    bytes: 0,
                    created_utc: None,
                    disc_rows: None,
                },
                original: Archive {
                    path: rel.clone(),
                    sha256: hash(&[]),
                    bytes: 0,
                },
            });
            fs::create_dir_all(self.file.parent().unwrap())
                .map_err(|_| "Cannot create language folder.")?;
        }
        let entry = lib
            .records
            .iter_mut()
            .find(|r| r.code == self.code)
            .ok_or("Language missing from index.")?;
        let original = if adding {
            Vec::new()
        } else {
            read(&arch, LIMIT)?
        };
        if entry.original.path != rel
            || entry.database.path != format!("Databases/{}/keydb.cfg", entry.language)
            || !LANGS.contains(&(self.code, entry.language.as_str()))
            || entry.database.sha256 != hash(&old)
            || entry.original.sha256 != hash(&original)
        {
            return Err("Collection changed. Verify it before updating.".into());
        }

        let mut replace = |path: &str, before: &str, after: &str| -> Result<()> {
            let key = format!("{before}  {path}\n");
            if lines.matches(&key).count() != 1 {
                return Err("Collection checksum mismatch.".into());
            }
            lines = lines.replace(&key, &format!("{after}  {path}\n"));
            Ok(())
        };
        for (name, sha, size, bytes) in [
            (
                &entry.database.path,
                &mut entry.database.sha256,
                &mut entry.database.bytes,
                &data,
            ),
            (
                &entry.original.path,
                &mut entry.original.sha256,
                &mut entry.original.bytes,
                &zip,
            ),
        ] {
            let digest = hash(bytes);
            replace(name, sha, &digest)?;
            *sha = digest;
            *size = bytes.len();
        }
        entry.database.created_utc = Some(stamp.format("%d-%b-%y %H:%M:%S UTC").to_string());
        entry.database.disc_rows = Some(count);
        let mut updated = serde_json::to_vec_pretty(&lib).map_err(|_| "Cannot serialize index.")?;
        updated.push(b'\n');
        replace("Library.json", &hash(&json), &hash(&updated))?;
        commit(
            dir,
            self.code,
            vec![
                (arch, original, zip),
                (index, json, updated),
                (sums, manifest, lines.into_bytes()),
                (self.file.clone(), old, data),
            ],
        )?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(day: u8) -> Vec<u8> {
        let mut text =
            format!("; # AACS keydb.cfg file created on Sunday, {day:02}-Dec-26 20:00:00 UTC\n");
        for i in 0..1000 {
            text += &format!("0x{i:040x} = synthetic\n")
        }
        text.into_bytes()
    }
    fn packed(name: &str, data: &[u8]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(vec![]));
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
        zip.finish().unwrap().into_inner()
    }
    #[test]
    fn all_editions_use_the_same_collection() {
        let t = Target {
            file: PathBuf::from("Downloads/Norwegian/keydb.cfg"),
            root: None,
            code: "nor",
        };
        let all = t.editions();
        assert_eq!(all.len(), 16);
        assert_eq!(all[1].file, t.file);
        assert_eq!(
            all.iter()
                .map(|x| x.code)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            16
        );
    }
    fn update_fixture() -> tempfile::TempDir {
        // macOS may expose the temporary directory through /var or /tmp symlinks.
        #[cfg(unix)]
        return tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        #[cfg(not(unix))]
        tempfile::tempdir().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn linked_update_parent_is_rejected() {
        let dir = update_fixture();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(dir.path(), &alias).unwrap();
        assert!(regular(&alias.join("keydb.cfg")).is_err());
        assert!(regular(&dir.path().join("keydb.cfg")).is_ok());
    }

    #[test]
    fn first_install_update_cleanup_and_reject_invalid() {
        let dir = update_fixture();
        let t = Target {
            file: dir.path().join("keydb.cfg"),
            root: None,
            code: "eng",
        };
        let old = sample(12);
        let new = sample(13);
        t.install(packed("keydb.cfg", &old)).unwrap();
        for bad in [
            vec![0],
            packed("../keydb.cfg", &new),
            packed("keydb.cfg", b"bad"),
            packed("keydb.cfg", &old),
            packed("keydb.cfg", &sample(11)),
        ] {
            assert!(!t.install(bad).unwrap_or(false));
            assert!(fs::read(&t.file).unwrap() == old);
        }
        t.install(packed("keydb.cfg", &new)).unwrap();
        assert!(fs::read(&t.file).unwrap() == new);
        assert!(!dir.path().join("Recovery").exists());
        let stamp = date(&new).unwrap() + chrono::Duration::seconds(8);
        assert!(t.status(Ok(stamp)).starts_with("Newer"));
        t.remember(stamp, &hash(&new)).unwrap();
        assert_eq!(t.status(Ok(stamp)), "Current");
        assert!(t
            .status(Ok(stamp + chrono::Duration::minutes(1)))
            .starts_with("Newer"));
        let mut altered = new.clone();
        altered.push(b' ');
        fs::write(&t.file, altered).unwrap();
        assert!(t.status(Ok(stamp)).starts_with("Newer"));
    }
    #[test]
    fn failed_commit_keeps_recovery_set() {
        let dir = update_fixture();
        let root = dir.path();
        let one = root.join("one");
        fs::write(&one, b"before").unwrap();
        let bad = root.join("missing/two");
        assert!(commit(
            root,
            "eng",
            vec![
                (one.clone(), b"before".to_vec(), b"after".to_vec()),
                (bad, vec![], b"x".to_vec())
            ]
        )
        .is_err());
        assert_eq!(fs::read(one).unwrap(), b"before");
        let saved = fs::read_dir(root.join("Recovery"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read(saved.join("one")).unwrap(), b"before");
    }
    #[test]
    fn collection_update() {
        let tmp = update_fixture();
        let root = tmp.path();
        let db = "Databases/English/keydb.cfg";
        let arch = "Originals/keydb_eng.zip";
        let old = sample(12);
        let zip = packed("keydb.cfg", &old);
        let mut sums = String::new();
        for (name, bytes) in [(db, &old), (arch, &zip)] {
            let p = root.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
            sums += &format!("{}  {name}\n", hash(bytes));
        }
        sums += &format!("{}  Reference/test.cfg\n", hash(b"example"));
        let record = Record {
            path: db.into(),
            bytes: old.len(),
            sha256: hash(&old),
            created_utc: None,
            disc_rows: Some(1000),
        };
        let original = Archive {
            path: arch.into(),
            bytes: zip.len(),
            sha256: hash(&zip),
        };
        let lib = Library {
            schema: 1,
            algorithm: "SHA-256".into(),
            records: vec![Entry {
                language: "English".into(),
                code: "eng".into(),
                database: record.clone(),
                original,
            }],
            reference_only: record,
        };
        let json = serde_json::to_vec_pretty(&lib).unwrap();
        fs::write(root.join("Library.json"), &json).unwrap();
        sums += &format!("{}  Library.json\n", hash(&json));
        let t = target(root.join(db).to_str().unwrap(), 1).unwrap();
        assert_eq!(t.code, "eng");
        let new = sample(13);
        let update = packed("keydb.cfg", &new);
        fs::write(root.join("SHA256SUMS"), "bad").unwrap();
        assert!(t.install(update.clone()).is_err());
        assert!(fs::read(&t.file).unwrap() == old);
        fs::write(root.join("SHA256SUMS"), sums).unwrap();
        t.install(update.clone()).unwrap();
        assert!(fs::read(&t.file).unwrap() == new);
        assert!(fs::read(root.join(arch)).unwrap() == update);
        let list = fs::read_to_string(root.join("SHA256SUMS")).unwrap();
        for path in [db, arch, "Library.json"] {
            assert!(list.contains(&format!(
                "{}  {path}\n",
                hash(&fs::read(root.join(path)).unwrap())
            )));
        }
        let parsed: Library =
            serde_json::from_slice(&fs::read(root.join("Library.json")).unwrap()).unwrap();
        assert_eq!(
            parsed.records[0]
                .database
                .created_utc
                .as_deref()
                .unwrap_or_default(),
            "13-Dec-26 20:00:00 UTC"
        );
        for item in t
            .editions()
            .iter()
            .filter(|item| matches!(item.code, "ces" | "rus"))
        {
            assert!(item.install(update.clone()).unwrap());
            assert!(!item.install(update.clone()).unwrap());
            assert!(item.file.is_file());
        }
        let bytes = fs::read(root.join("Library.json")).unwrap();
        let parsed: Library = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.records.len(), 3);
        let sums = fs::read_to_string(root.join("SHA256SUMS")).unwrap();
        assert!(sums.contains(&format!("{}  Library.json", hash(&bytes))));
        assert!(sums.contains("Databases/Czech/keydb.cfg"));
        assert!(sums.contains("Originals/keydb_rus.zip"));
    }
}
