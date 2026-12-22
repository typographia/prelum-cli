//! Native file-backed content-addressed store for persistent hosts.
//!
//! Entries live in one directory, named by the lowercase hexadecimal SHA-256
//! digest of their contents (64 hex characters, no extension).  The digest is
//! the only component of the path, so a lookup cannot escape the directory.
//!
//! Capacity is a deterministic count bound (`max_entries`): when a put exceeds
//! the bound, or when [`FileStore::prune`] is called, lexicographically
//! smallest digest filenames are removed first.  File times are never consulted.
//! A bound of zero disables writes while still returning the content digest.
//!
//! Writes are atomic: bytes go to a hidden temporary file in the same
//! directory, are flushed and synced, then renamed over the destination.
//! Reads verify the digest, so missing, truncated, unreadable or corrupt
//! entries are cache misses.  A subsequent put replaces a corrupt destination.
//!
//! [`KeyedStore`] wraps a `FileStore` for incremental-build artifacts addressed
//! by a logical cache key (for example from `prelum_input::KeyBuilder`) rather
//! than by payload digest alone.  Its files are named `keyed-<key-hex>` and
//! contain a deterministic record with the key, payload digest and payload.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use prelum_input::{ContentStore, Digest, DocumentState, KeyBuilder, Personality};

const ENTRY_NAME_LEN: usize = 64;
const KEYED_PREFIX: &str = "keyed-";
const KEYED_HEADER_LEN: usize = 64;
const DOCUMENT_STATE_MAGIC: &[u8; 8] = b"PLUMDS01";

/// Schema version of CLI persistent report artifacts.
pub const ARTIFACT_SCHEMA: u64 = 1;

/// Key domain for fixed-point report artifacts.
pub const REPORT_ARTIFACT_DOMAIN: &str = "prelum.cli.fixed_point.reports.v1";

/// Hidden inputs shared by every CLI artifact key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyContext {
    pub schema: u64,
    pub engine: u64,
    pub personality: Personality,
    pub options: Digest,
    pub date: i64,
    pub machine: String,
}

impl KeyContext {
    /// Build a key context with the current artifact schema.
    #[must_use]
    pub fn new(
        engine: u64,
        personality: Personality,
        options: Digest,
        date: i64,
        machine: impl Into<String>,
    ) -> Self {
        Self {
            schema: ARTIFACT_SCHEMA,
            engine,
            personality,
            options,
            date,
            machine: machine.into(),
        }
    }

    /// Derive a domain-separated key from this context and extra inputs.
    #[must_use]
    pub fn key(&self, domain: &str, fields: &[(&str, &[u8])]) -> Digest {
        let mut builder = KeyBuilder::new(domain);
        builder
            .u64("schema", self.schema)
            .u64("engine", self.engine)
            .personality("personality", self.personality)
            .digest("options", self.options)
            .i64("date", self.date)
            .str("machine", &self.machine);
        for (tag, value) in fields {
            builder.bytes(tag, value);
        }
        builder.finish()
    }
}

/// Encode a document report state into a deterministic persistent artifact.
#[must_use]
pub fn encode_document_state(state: &DocumentState) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(DOCUMENT_STATE_MAGIC);
    let count = u32::try_from(state.len()).expect("report file count fits in u32");
    out.extend_from_slice(&count.to_le_bytes());
    for (name, bytes) in state.files() {
        let name_len = u32::try_from(name.len()).expect("report name fits in u32");
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    out
}

struct Decoder<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Decoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn u32(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Option<u64> {
        let bytes: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(bytes))
    }

    fn is_empty(&self) -> bool {
        self.at == self.bytes.len()
    }
}

/// Decode a report artifact, rejecting malformed or trailing bytes.
#[must_use]
pub fn decode_document_state(bytes: &[u8]) -> Option<DocumentState> {
    let mut decoder = Decoder::new(bytes);
    let magic = decoder.take(DOCUMENT_STATE_MAGIC.len())?;
    if magic != DOCUMENT_STATE_MAGIC {
        return None;
    }
    let count = usize::try_from(decoder.u32()?).ok()?;
    let mut state = DocumentState::new();
    let mut seen = BTreeMap::new();
    for _ in 0..count {
        let name_len = usize::try_from(decoder.u32()?).ok()?;
        let name = std::str::from_utf8(decoder.take(name_len)?).ok()?;
        let data_len = usize::try_from(decoder.u64()?).ok()?;
        let data = decoder.take(data_len)?;
        if seen.insert(name.to_string(), ()).is_some() {
            return None;
        }
        state.set(name, data.to_vec());
    }
    decoder.is_empty().then_some(state)
}

/// Load a verified report artifact, treating corruption as a miss.
#[must_use]
pub fn load_document_state(store: &KeyedStore, key: Digest) -> Option<DocumentState> {
    let bytes = store.get_verified(key)?;
    decode_document_state(&bytes)
}

/// Store a report artifact, skipping the write when the bytes are unchanged.
pub fn save_document_state(store: &mut KeyedStore, key: Digest, state: &DocumentState) -> Digest {
    let bytes = encode_document_state(state);
    let digest = Digest::of(&bytes);
    if store.get_verified(key).as_deref() == Some(bytes.as_slice()) {
        return digest;
    }
    store.put(key, &bytes);
    digest
}

/// A content-addressed store backed by a directory on the native filesystem.
#[derive(Debug)]
pub struct FileStore {
    dir: PathBuf,
    max_entries: usize,
    temp_seq: u64,
}

impl FileStore {
    /// Open or create `dir` with a deterministic count bound of `max_entries`.
    ///
    /// A zero bound disables writes; `put` still returns the content digest.
    /// An empty or non-directory path is an error.
    pub fn open(dir: impl Into<PathBuf>, max_entries: usize) -> io::Result<Self> {
        let dir = dir.into();
        if dir.as_os_str().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty store directory",
            ));
        }
        fs::create_dir_all(&dir)?;
        if !fs::metadata(&dir)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "store path is not a directory",
            ));
        }
        Ok(Self {
            dir,
            max_entries,
            temp_seq: 0,
        })
    }

    /// Open or create `dir` without an entry-count bound.
    pub fn open_unbounded(dir: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open(dir, usize::MAX)
    }

    /// The store directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The configured entry-count bound.
    #[must_use]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Number of digest-named entry files currently in the directory.
    ///
    /// Unrelated files and temporary files are not counted.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entry_names().len()
    }

    /// Whether there are no digest-named entry files in the directory.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remove entries beyond `max_entries`, smallest digest name first.
    ///
    /// Returns the number of entry files removed.  Failures are ignored, so
    /// this never panics; unrelated files are left untouched and the configured
    /// bound is not changed.
    pub fn prune(&mut self, max_entries: usize) -> usize {
        self.prune_to(max_entries)
    }

    fn entry_path(&self, key: Digest) -> PathBuf {
        self.dir.join(key.to_hex())
    }

    fn entry_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return names;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if is_entry_name(&name) {
                names.push(name);
            }
        }
        names.sort_unstable();
        names
    }

    fn read_entry(&self, key: Digest) -> Option<Vec<u8>> {
        let bytes = fs::read(self.entry_path(key)).ok()?;
        (Digest::of(&bytes) == key).then_some(bytes)
    }

    fn create_temp(&mut self) -> io::Result<(PathBuf, File)> {
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = self.temp_seq;
            self.temp_seq = self.temp_seq.wrapping_add(1);
            let path = self.dir.join(format!(".tmp-{pid}-{seq}"));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((path, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate temporary file",
        ))
    }

    fn write_entry(&mut self, key: Digest, bytes: &[u8]) -> io::Result<()> {
        let target = self.entry_path(key);
        self.write_atomic_at(&target, bytes)
    }

    fn write_atomic_at(&mut self, target: &Path, bytes: &[u8]) -> io::Result<()> {
        let (tmp_path, mut file) = self.create_temp()?;
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        if let Err(error) = written {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }
        drop(file);
        if let Err(error) = fs::rename(&tmp_path, target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }
        Ok(())
    }

    fn prune_to(&mut self, max_entries: usize) -> usize {
        let names = self.entry_names();
        prune_names(&self.dir, &names, max_entries)
    }
}

/// A keyed-asset facade over [`FileStore`] for persistent cache entries.
///
/// Files are named `keyed-<key-hex>` and hold a deterministic record of
/// `[32-byte key digest][32-byte payload digest][payload bytes]`.  A load
/// verifies both the key header and the payload digest, so truncated, corrupt
/// or mismatched records are misses.  Capacity is the wrapped store's
/// `max_entries`, and pruning removes lexicographically smallest key names.
#[derive(Debug)]
pub struct KeyedStore {
    inner: FileStore,
}

impl KeyedStore {
    /// Wrap an existing [`FileStore`].
    #[must_use]
    pub fn new(inner: FileStore) -> Self {
        Self { inner }
    }

    /// Open or create `dir` with a deterministic count bound of `max_entries`.
    pub fn open(dir: impl Into<PathBuf>, max_entries: usize) -> io::Result<Self> {
        FileStore::open(dir, max_entries).map(Self::new)
    }

    /// Open or create `dir` without an entry-count bound.
    pub fn open_unbounded(dir: impl Into<PathBuf>) -> io::Result<Self> {
        FileStore::open_unbounded(dir).map(Self::new)
    }

    /// The wrapped content-addressed store.
    #[must_use]
    pub fn file_store(&self) -> &FileStore {
        &self.inner
    }

    /// The store directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.inner.dir()
    }

    /// The configured entry-count bound.
    #[must_use]
    pub fn max_entries(&self) -> usize {
        self.inner.max_entries()
    }

    /// Number of keyed entry files currently in the directory.
    ///
    /// Content-addressed entries, unrelated files and temporary files are not
    /// counted.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keyed_names().len()
    }

    /// Whether there are no keyed entry files in the directory.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Store `bytes` under logical cache key `key`, returning their digest.
    ///
    /// Replaces any existing record for `key` atomically.  A zero-bound store
    /// writes nothing but still returns the payload digest.
    pub fn put(&mut self, key: Digest, bytes: &[u8]) -> Digest {
        let payload_digest = Digest::of(bytes);
        if self.inner.max_entries == 0 {
            return payload_digest;
        }
        let mut record = Vec::with_capacity(KEYED_HEADER_LEN + bytes.len());
        record.extend_from_slice(key.as_bytes());
        record.extend_from_slice(payload_digest.as_bytes());
        record.extend_from_slice(bytes);
        let target = self.entry_path(key);
        let _ = fs::create_dir_all(&self.inner.dir);
        if self.inner.write_atomic_at(&target, &record).is_ok() {
            let _ = self.prune_to(self.inner.max_entries);
        }
        payload_digest
    }

    /// Fetch the verified payload stored under `key`, if any.
    fn get_verified_inner(&self, key: Digest) -> Option<Vec<u8>> {
        let record = fs::read(self.entry_path(key)).ok()?;
        decode_keyed_record(key, &record)
    }

    /// Fetch the payload stored under `key`, verifying its key and digest.
    ///
    /// Missing, truncated, unreadable or corrupt records return `None`.
    #[must_use]
    pub fn get(&self, key: Digest) -> Option<Vec<u8>> {
        self.get_verified_inner(key)
    }

    /// Fetch the payload stored under `key`, verifying its key and digest.
    ///
    /// Equivalent to [`Self::get`]; corruption is always treated as a miss.
    #[must_use]
    pub fn get_verified(&self, key: Digest) -> Option<Vec<u8>> {
        self.get_verified_inner(key)
    }

    /// Remove keyed entries beyond `max_entries`, smallest key name first.
    ///
    /// Returns the number of keyed entry files removed.  Unrelated files and
    /// content-addressed entries are left untouched; the configured bound is
    /// not changed.
    pub fn prune(&mut self, max_entries: usize) -> usize {
        self.prune_to(max_entries)
    }

    fn entry_path(&self, key: Digest) -> PathBuf {
        self.inner
            .dir
            .join(format!("{KEYED_PREFIX}{}", key.to_hex()))
    }

    fn keyed_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let Ok(entries) = fs::read_dir(&self.inner.dir) else {
            return names;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if is_keyed_name(&name) {
                names.push(name);
            }
        }
        names.sort_unstable();
        names
    }

    fn prune_to(&mut self, max_entries: usize) -> usize {
        let names = self.keyed_names();
        prune_names(&self.inner.dir, &names, max_entries)
    }
}

impl ContentStore for FileStore {
    fn get(&self, key: Digest) -> Option<Vec<u8>> {
        self.read_entry(key)
    }

    fn put(&mut self, bytes: &[u8]) -> Digest {
        let key = Digest::of(bytes);
        if self.max_entries == 0 {
            return key;
        }
        let _ = fs::create_dir_all(&self.dir);
        if self.write_entry(key, bytes).is_ok() {
            let _ = self.prune_to(self.max_entries);
        }
        key
    }

    fn get_verified(&self, key: Digest) -> Option<Vec<u8>> {
        self.read_entry(key)
    }
}

fn is_entry_name(name: &str) -> bool {
    name.len() == ENTRY_NAME_LEN
        && name
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_keyed_name(name: &str) -> bool {
    name.strip_prefix(KEYED_PREFIX).is_some_and(is_entry_name)
}

fn decode_keyed_record(key: Digest, record: &[u8]) -> Option<Vec<u8>> {
    if record.len() < KEYED_HEADER_LEN {
        return None;
    }
    let stored_key: [u8; 32] = record.get(..32)?.try_into().ok()?;
    let expected: [u8; 32] = record.get(32..KEYED_HEADER_LEN)?.try_into().ok()?;
    if Digest::from_bytes(stored_key) != key {
        return None;
    }
    let payload = record.get(KEYED_HEADER_LEN..)?;
    if Digest::of(payload) == Digest::from_bytes(expected) {
        Some(payload.to_vec())
    } else {
        None
    }
}

fn prune_names(dir: &Path, names: &[String], max_entries: usize) -> usize {
    if names.len() <= max_entries {
        return 0;
    }
    let remove_count = names.len() - max_entries;
    let mut removed = 0;
    for name in &names[..remove_count] {
        if fs::remove_file(dir.join(name)).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use prelum_input::{KeyBuilder, Personality};
    use std::sync::atomic::{AtomicU64, Ordering};

    const CHILD_DIR_ENV: &str = "PRELUM_CLI_STORE_CHILD_DIR";
    const CHILD_PHASE_ENV: &str = "PRELUM_CLI_STORE_CHILD_PHASE";
    const CROSS_KEYED_PAYLOAD: &[u8] = b"cross-process keyed artifact";
    const CROSS_CONTENT_PAYLOAD: &[u8] = b"cross-process content blob";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "prelum-cli-store-{}-{name}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("scratch directory");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn put_and_get_round_trip_with_safe_digest_names() {
        let tmp = TempDir::new("round-trip");
        let mut store = FileStore::open(tmp.path(), 8).expect("open store");
        let key = store.put(b"layout page one");
        assert_eq!(key, Digest::of(b"layout page one"));
        assert_eq!(store.get(key), Some(b"layout page one".to_vec()));
        assert_eq!(store.get_verified(key), Some(b"layout page one".to_vec()));
        assert_eq!(store.get(Digest::of(b"missing")), None);
        assert_eq!(store.get_verified(Digest::of(b"missing")), None);
        assert_eq!(store.put(b"layout page one"), key);
        assert_eq!(store.len(), 1);
        assert!(!store.is_empty());

        let path = tmp.path().join(key.to_hex());
        assert!(path.is_file());
        assert_eq!(fs::read(&path).expect("entry bytes"), b"layout page one");
        for entry in fs::read_dir(tmp.path()).expect("entries") {
            let name = entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("utf-8 name");
            assert!(is_entry_name(&name), "unexpected file {name}");
        }

        let empty = store.put(b"");
        assert_eq!(empty, Digest::of(b""));
        assert_eq!(store.get_verified(empty), Some(Vec::new()));
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn corrupt_or_unreadable_entries_are_misses_and_replaceable() {
        let tmp = TempDir::new("corrupt");
        let mut store = FileStore::open(tmp.path(), 8).expect("open store");
        let key = store.put(b"good layout");
        let path = tmp.path().join(key.to_hex());

        fs::write(&path, b"truncated").expect("truncate entry");
        assert_eq!(store.get(key), None);
        assert_eq!(store.get_verified(key), None);

        fs::write(&path, b"different bytes entirely").expect("corrupt entry");
        assert_eq!(store.get_verified(key), None);

        assert_eq!(store.put(b"good layout"), key);
        assert_eq!(store.get_verified(key), Some(b"good layout".to_vec()));
        assert_eq!(fs::read(&path).expect("repaired bytes"), b"good layout");
        assert!(fs::read_dir(tmp.path())
            .expect("entries")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".tmp-")));

        let unreadable = store.put(b"now a directory");
        let unreadable_path = tmp.path().join(unreadable.to_hex());
        fs::remove_file(&unreadable_path).expect("remove entry");
        fs::create_dir(&unreadable_path).expect("directory in its place");
        assert_eq!(store.get(unreadable), None);
        assert_eq!(store.get_verified(unreadable), None);
        fs::remove_dir(&unreadable_path).expect("remove blocking directory");
    }

    #[test]
    fn put_replaces_existing_entry_atomically_and_idempotently() {
        let tmp = TempDir::new("replace");
        let mut store = FileStore::open(tmp.path(), 8).expect("open store");
        let bytes = b"complete replacement";
        let key = Digest::of(bytes);
        let path = tmp.path().join(key.to_hex());
        fs::write(&path, b"stale partial file").expect("seed stale entry");

        assert_eq!(store.put(bytes), key);
        assert_eq!(fs::read(&path).expect("entry bytes"), bytes);
        assert_eq!(store.get_verified(key), Some(bytes.to_vec()));
        let before = fs::read_dir(tmp.path()).expect("entries").count();
        assert_eq!(store.put(bytes), key);
        assert_eq!(fs::read_dir(tmp.path()).expect("entries").count(), before);
        assert_eq!(fs::read(&path).expect("entry bytes"), bytes);
    }

    #[test]
    fn capacity_and_prune_evict_by_digest_name_not_mtime() {
        let tmp = TempDir::new("evict");
        let mut store = FileStore::open(tmp.path(), 3).expect("open store");
        let payloads: [&[u8]; 5] = [b"one", b"two", b"three", b"four", b"five"];
        let keys: Vec<Digest> = payloads.iter().map(|bytes| store.put(bytes)).collect();
        assert_eq!(store.len(), 3);

        let mut ordered: Vec<(String, Digest)> =
            keys.iter().map(|key| (key.to_hex(), *key)).collect();
        ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let first_kept = ordered.len() - 3;
        for (index, (name, key)) in ordered.iter().enumerate() {
            let expected = index >= first_kept;
            assert_eq!(tmp.path().join(name).exists(), expected);
            assert_eq!(store.get_verified(*key).is_some(), expected);
        }

        let unrelated = tmp.path().join("not-an-entry");
        fs::write(&unrelated, b"keep me").expect("unrelated file");
        assert_eq!(store.prune(1), 2);
        assert_eq!(store.len(), 1);
        assert!(tmp.path().join(&ordered[ordered.len() - 1].0).exists());
        assert!(unrelated.exists());
        assert_eq!(store.prune(0), 1);
        assert!(store.is_empty());
        assert!(unrelated.exists());
    }

    #[test]
    fn entries_are_reused_across_store_instances() {
        let tmp = TempDir::new("reopen");
        let first_key;
        {
            let mut writer = FileStore::open(tmp.path(), 4).expect("open writer");
            first_key = writer.put(b"persistent layout");
        }

        let mut second = FileStore::open(tmp.path(), 4).expect("reopen store");
        assert_eq!(
            second.get_verified(first_key),
            Some(b"persistent layout".to_vec())
        );
        let second_key = second.put(b"another layout");
        let third = FileStore::open(tmp.path(), 4).expect("reopen again");
        assert_eq!(
            third.get_verified(first_key),
            Some(b"persistent layout".to_vec())
        );
        assert_eq!(
            third.get_verified(second_key),
            Some(b"another layout".to_vec())
        );
        assert_eq!(third.len(), 2);
    }

    #[test]
    fn zero_capacity_stores_nothing() {
        let tmp = TempDir::new("zero");
        let mut store = FileStore::open(tmp.path(), 0).expect("open store");
        let key = store.put(b"discarded");
        assert_eq!(key, Digest::of(b"discarded"));
        assert_eq!(store.get(key), None);
        assert_eq!(store.get_verified(key), None);
        assert_eq!(store.len(), 0);
        assert!(fs::read_dir(tmp.path()).expect("entries").next().is_none());
    }

    #[test]
    fn invalid_directories_are_errors_and_missing_ones_are_handled() {
        let tmp = TempDir::new("invalid");
        assert!(FileStore::open("", 4).is_err());
        assert!(FileStore::open("", 0).is_err());

        let file = tmp.path().join("regular-file");
        fs::write(&file, b"not a directory").expect("regular file");
        assert!(FileStore::open(&file, 4).is_err());
        assert!(FileStore::open(file.join("child"), 4).is_err());

        let nested = tmp.path().join("a/b/c");
        let mut store = FileStore::open(&nested, 2).expect("create nested directory");
        let key = store.put(b"nested layout");
        assert_eq!(store.get_verified(key), Some(b"nested layout".to_vec()));

        let removed = tmp.path().join("removed");
        let mut reopened = FileStore::open(&removed, 2).expect("open temporary store");
        fs::remove_dir_all(&removed).expect("remove store directory");
        let fresh = reopened.put(b"recreated layout");
        assert_eq!(
            reopened.get_verified(fresh),
            Some(b"recreated layout".to_vec())
        );

        fs::remove_dir_all(&removed).expect("remove recreated directory");
        fs::write(&removed, b"now a file").expect("block directory");
        let blocked = reopened.put(b"cannot be written");
        assert_eq!(blocked, Digest::of(b"cannot be written"));
        assert_eq!(reopened.get(blocked), None);
        assert_eq!(reopened.len(), 0);
    }

    fn asset_key(
        domain: &str,
        personality: Personality,
        schema: u64,
        options: &str,
        date: i64,
        machine: &str,
    ) -> Digest {
        let mut builder = KeyBuilder::new(domain);
        builder
            .personality("personality", personality)
            .u64("schema", schema)
            .str("options", options)
            .i64("date", date)
            .str("machine", machine);
        builder.finish()
    }

    fn base_key() -> Digest {
        asset_key(
            "prelum.layout.asset.v1",
            Personality::PdfTeX,
            1,
            "default",
            1_700_000_000,
            "linux-x86_64",
        )
    }

    fn changed_keys() -> [Digest; 5] {
        [
            asset_key(
                "prelum.layout.asset.v1",
                Personality::XeTeX,
                1,
                "default",
                1_700_000_000,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                2,
                "default",
                1_700_000_000,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                1,
                "tracing",
                1_700_000_000,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                1,
                "default",
                1_700_000_001,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                1,
                "default",
                1_700_000_000,
                "darwin-arm64",
            ),
        ]
    }

    fn variant_payload(index: usize) -> Vec<u8> {
        format!("cross-process variant artifact {index}").into_bytes()
    }

    fn expected_keyed_record(key: Digest, payload: &[u8]) -> Vec<u8> {
        let mut record = Vec::with_capacity(KEYED_HEADER_LEN + payload.len());
        record.extend_from_slice(key.as_bytes());
        record.extend_from_slice(Digest::of(payload).as_bytes());
        record.extend_from_slice(payload);
        record
    }

    fn snapshot_dir(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(dir)
            .expect("snapshot directory")
            .map(|entry| {
                let entry = entry.expect("snapshot entry");
                let name = entry
                    .file_name()
                    .into_string()
                    .expect("utf-8 snapshot name");
                let bytes = fs::read(entry.path()).expect("snapshot bytes");
                (name, bytes)
            })
            .collect();
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        files
    }

    fn assert_child_succeeds(dir: &Path, phase: &str) {
        let exe = std::env::current_exe().expect("current test binary");
        let output = std::process::Command::new(exe)
            .arg("store::tests::keyed_store_child_process")
            .arg("--exact")
            .arg("--ignored")
            .arg("--nocapture")
            .env(CHILD_DIR_ENV, dir)
            .env(CHILD_PHASE_ENV, phase)
            .output()
            .expect("spawn child store process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "child phase {phase} failed: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        assert!(
            stdout.contains("1 passed") && stdout.contains("keyed_store_child_process"),
            "child phase {phase} did not run the helper:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    #[test]
    fn keyed_store_invalidates_on_schema_personality_options_date_and_machine() {
        let tmp = TempDir::new("keyed-variants");
        let mut store = KeyedStore::open(tmp.path(), 16).expect("open keyed store");
        let base = base_key();
        let base_payload = b"base artifact";
        assert_eq!(store.put(base, base_payload), Digest::of(base_payload));
        assert_eq!(store.get(base), Some(base_payload.to_vec()));
        assert_eq!(store.get_verified(base), Some(base_payload.to_vec()));

        let variants = [
            asset_key(
                "prelum.layout.asset.v1",
                Personality::XeTeX,
                1,
                "default",
                1_700_000_000,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                2,
                "default",
                1_700_000_000,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                1,
                "tracing",
                1_700_000_000,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                1,
                "default",
                1_700_000_001,
                "linux-x86_64",
            ),
            asset_key(
                "prelum.layout.asset.v1",
                Personality::PdfTeX,
                1,
                "default",
                1_700_000_000,
                "darwin-arm64",
            ),
        ];
        for (index, variant) in variants.iter().enumerate() {
            assert_ne!(*variant, base);
            for other in &variants[..index] {
                assert_ne!(*variant, *other);
            }
            assert_eq!(store.get(*variant), None);
            let payload = format!("variant artifact {index}");
            let digest = store.put(*variant, payload.as_bytes());
            assert_eq!(digest, Digest::of(payload.as_bytes()));
            assert_eq!(
                store.get_verified(*variant),
                Some(payload.as_bytes().to_vec())
            );
        }
        assert_eq!(store.get_verified(base), Some(base_payload.to_vec()));
        assert_eq!(store.len(), 6);
        assert!(tmp
            .path()
            .join(format!("keyed-{}", base.to_hex()))
            .is_file());

        let same_bytes_key = asset_key(
            "prelum.layout.asset.v1",
            Personality::LuaTeX,
            1,
            "default",
            1_700_000_000,
            "linux-x86_64",
        );
        assert_ne!(same_bytes_key, base);
        assert_eq!(
            store.put(same_bytes_key, base_payload),
            Digest::of(base_payload)
        );
        assert!(tmp
            .path()
            .join(format!("keyed-{}", same_bytes_key.to_hex()))
            .is_file());
        assert_eq!(
            store.get_verified(same_bytes_key),
            Some(base_payload.to_vec())
        );
        assert_eq!(store.get_verified(base), Some(base_payload.to_vec()));
        assert_eq!(store.len(), 7);
    }

    #[test]
    fn keyed_corrupt_or_truncated_records_are_misses_and_repairable() {
        let tmp = TempDir::new("keyed-corrupt");
        let mut store = KeyedStore::open(tmp.path(), 8).expect("open keyed store");
        let key = base_key();
        let payload = b"keyed artifact bytes";
        let path = tmp.path().join(format!("keyed-{}", key.to_hex()));
        assert_eq!(store.put(key, payload), Digest::of(payload));
        assert_eq!(store.get_verified(key), Some(payload.to_vec()));
        let good = fs::read(&path).expect("record bytes");
        assert!(good.len() > KEYED_HEADER_LEN);

        fs::write(&path, b"short").expect("truncate header");
        assert_eq!(store.get(key), None);
        assert_eq!(store.get_verified(key), None);

        fs::write(&path, &good[..KEYED_HEADER_LEN - 1]).expect("truncated header");
        assert_eq!(store.get_verified(key), None);

        fs::write(&path, &good[..good.len() - 1]).expect("truncated payload");
        assert_eq!(store.get_verified(key), None);

        let mut flipped = good.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0xff;
        fs::write(&path, &flipped).expect("corrupt payload");
        assert_eq!(store.get(key), None);
        assert_eq!(store.get_verified(key), None);

        let mut wrong_key_header = good.clone();
        wrong_key_header[0] ^= 0xff;
        fs::write(&path, &wrong_key_header).expect("corrupt key header");
        assert_eq!(store.get_verified(key), None);

        assert_eq!(store.put(key, payload), Digest::of(payload));
        assert_eq!(store.get_verified(key), Some(payload.to_vec()));
        assert_eq!(fs::read(&path).expect("repaired record"), good);
        assert!(fs::read_dir(tmp.path())
            .expect("entries")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".tmp-")));

        let other = asset_key(
            "prelum.layout.asset.v1",
            Personality::XeTeX,
            9,
            "default",
            1_700_000_000,
            "linux-x86_64",
        );
        store.put(other, b"other artifact");
        let other_path = tmp.path().join(format!("keyed-{}", other.to_hex()));
        fs::remove_file(&other_path).expect("remove other record");
        fs::create_dir(&other_path).expect("directory in its place");
        assert_eq!(store.get(other), None);
        assert_eq!(store.get_verified(other), None);
        fs::remove_dir(&other_path).expect("remove blocking directory");
    }

    #[test]
    fn keyed_put_replaces_atomically_and_records_are_deterministic() {
        let tmp = TempDir::new("keyed-replace");
        let mut store = KeyedStore::open(tmp.path(), 8).expect("open keyed store");
        let key = base_key();
        let path = tmp.path().join(format!("keyed-{}", key.to_hex()));
        let old_digest = store.put(key, b"first artifact");
        assert_eq!(old_digest, Digest::of(b"first artifact"));
        let old_record = fs::read(&path).expect("old record");

        let new_digest = store.put(key, b"second artifact");
        assert_eq!(new_digest, Digest::of(b"second artifact"));
        assert_ne!(old_digest, new_digest);
        assert_eq!(store.get_verified(key), Some(b"second artifact".to_vec()));
        assert_eq!(store.len(), 1);
        let new_record = fs::read(&path).expect("new record");
        assert_ne!(old_record, new_record);
        assert!(fs::read_dir(tmp.path())
            .expect("entries")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".tmp-")));

        store.put(key, b"second artifact");
        assert_eq!(fs::read(&path).expect("same record"), new_record);

        let other = TempDir::new("keyed-replace-copy");
        let mut copy = KeyedStore::open(other.path(), 8).expect("open copy store");
        copy.put(key, b"second artifact");
        let copy_path = other.path().join(format!("keyed-{}", key.to_hex()));
        assert_eq!(fs::read(&copy_path).expect("copy record"), new_record);
    }

    #[test]
    fn keyed_entries_are_reused_across_file_store_instances() {
        let tmp = TempDir::new("keyed-reopen");
        let key = base_key();
        let payload = b"persistent keyed artifact";
        {
            let mut writer = KeyedStore::open(tmp.path(), 8).expect("open writer");
            writer.put(key, payload);
        }
        let reader = KeyedStore::new(FileStore::open(tmp.path(), 8).expect("reopen file store"));
        assert_eq!(reader.get_verified(key), Some(payload.to_vec()));
        assert_eq!(reader.file_store().len(), 0);
        assert_eq!(reader.file_store().get(key), None);

        let mut second = KeyedStore::open(tmp.path(), 8).expect("second keyed store");
        assert_eq!(second.get(key), Some(payload.to_vec()));
        let second_key = asset_key(
            "prelum.layout.asset.v1",
            Personality::LuaTeX,
            2,
            "default",
            1_700_000_000,
            "linux-x86_64",
        );
        second.put(second_key, b"second keyed payload");
        let third = KeyedStore::open(tmp.path(), 8).expect("third keyed store");
        assert_eq!(third.get_verified(key), Some(payload.to_vec()));
        assert_eq!(
            third.get_verified(second_key),
            Some(b"second keyed payload".to_vec())
        );
        assert_eq!(third.len(), 2);
    }

    #[test]
    fn keyed_capacity_prune_evicts_by_key_name_and_ignores_other_files() {
        let tmp = TempDir::new("keyed-evict");
        let mut store = KeyedStore::open(tmp.path(), 3).expect("open keyed store");
        let keys: Vec<Digest> = (0..5)
            .map(|index| {
                asset_key(
                    "prelum.layout.asset.v1",
                    Personality::PdfTeX,
                    index,
                    "default",
                    1_700_000_000,
                    "linux-x86_64",
                )
            })
            .collect();
        for (index, key) in keys.iter().enumerate() {
            let payload = format!("artifact {index}");
            assert_eq!(
                store.put(*key, payload.as_bytes()),
                Digest::of(payload.as_bytes())
            );
        }
        assert_eq!(store.len(), 3);

        let mut ordered: Vec<(String, Digest)> = keys
            .iter()
            .map(|key| (format!("keyed-{}", key.to_hex()), *key))
            .collect();
        ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let first_kept = ordered.len() - 3;
        for (index, (name, key)) in ordered.iter().enumerate() {
            let expected = index >= first_kept;
            assert_eq!(tmp.path().join(name).exists(), expected);
            assert_eq!(store.get_verified(*key).is_some(), expected);
        }

        let unrelated = tmp.path().join("notes.txt");
        let temp = tmp.path().join(".tmp-stale-1");
        let raw = tmp.path().join(Digest::of(b"raw content").to_hex());
        let malformed = tmp.path().join("keyed-not-a-digest");
        fs::write(&unrelated, b"keep").expect("unrelated file");
        fs::write(&temp, b"stale temp").expect("temp file");
        fs::write(&raw, b"raw content").expect("raw entry");
        fs::write(&malformed, b"bad keyed name").expect("malformed keyed file");
        assert_eq!(store.len(), 3);

        assert_eq!(store.prune(1), 2);
        assert_eq!(store.len(), 1);
        assert!(tmp.path().join(&ordered[ordered.len() - 1].0).exists());
        for file in [&unrelated, &temp, &raw, &malformed] {
            assert!(file.exists());
        }
        assert_eq!(store.prune(0), 1);
        assert!(store.is_empty());
        for file in [&unrelated, &temp, &raw, &malformed] {
            assert!(file.exists());
        }
    }

    #[test]
    fn keyed_zero_capacity_and_invalid_dirs_are_handled() {
        let tmp = TempDir::new("keyed-invalid");
        assert!(KeyedStore::open("", 4).is_err());
        let file = tmp.path().join("regular-file");
        fs::write(&file, b"not a directory").expect("regular file");
        assert!(KeyedStore::open(&file, 4).is_err());

        let zero_dir = tmp.path().join("zero");
        let mut zero = KeyedStore::open(&zero_dir, 0).expect("open zero store");
        let key = base_key();
        let digest = zero.put(key, b"discarded");
        assert_eq!(digest, Digest::of(b"discarded"));
        assert_eq!(zero.get(key), None);
        assert_eq!(zero.get_verified(key), None);
        assert_eq!(zero.len(), 0);
        assert!(fs::read_dir(&zero_dir).expect("entries").next().is_none());
    }

    #[test]
    #[ignore = "re-executed by the cross-process store test"]
    fn keyed_store_child_process() {
        let Some(dir) = std::env::var_os(CHILD_DIR_ENV) else {
            return;
        };
        let phase = std::env::var(CHILD_PHASE_ENV).expect("child phase is set");
        let dir = PathBuf::from(dir);
        let base = base_key();
        let base_payload_digest = Digest::of(CROSS_KEYED_PAYLOAD);
        let content_digest = Digest::of(CROSS_CONTENT_PAYLOAD);
        let base_record = expected_keyed_record(base, CROSS_KEYED_PAYLOAD);

        match phase.as_str() {
            "write" => {
                let mut keyed = KeyedStore::open(&dir, 16).expect("child open keyed store");
                assert_eq!(keyed.put(base, CROSS_KEYED_PAYLOAD), base_payload_digest);
                assert_eq!(keyed.get_verified(base), Some(CROSS_KEYED_PAYLOAD.to_vec()));
                let mut content = FileStore::open(&dir, 16).expect("child open file store");
                assert_eq!(content.put(CROSS_CONTENT_PAYLOAD), content_digest);
                assert_eq!(
                    content.get_verified(content_digest),
                    Some(CROSS_CONTENT_PAYLOAD.to_vec())
                );
                assert_eq!(
                    fs::read(dir.join(format!("keyed-{}", base.to_hex())))
                        .expect("child base record"),
                    base_record
                );
                assert_eq!(
                    fs::read(dir.join(content_digest.to_hex())).expect("child content entry"),
                    CROSS_CONTENT_PAYLOAD
                );
                for entry in fs::read_dir(&dir).expect("child entries") {
                    let name = entry
                        .expect("child entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned();
                    assert!(!name.starts_with(".tmp-"), "leftover temp file {name}");
                }
            }
            "verify" => {
                let keyed = KeyedStore::open(&dir, 16).expect("child verify keyed store");
                assert_eq!(keyed.get_verified(base), Some(CROSS_KEYED_PAYLOAD.to_vec()));
                assert_eq!(keyed.get(base), Some(CROSS_KEYED_PAYLOAD.to_vec()));
                assert_eq!(
                    fs::read(dir.join(format!("keyed-{}", base.to_hex())))
                        .expect("child verify base record"),
                    base_record
                );
                assert_eq!(keyed.len(), 6);
                for (index, key) in changed_keys().iter().enumerate() {
                    let payload = variant_payload(index);
                    assert_eq!(
                        fs::read(dir.join(format!("keyed-{}", key.to_hex())))
                            .expect("child verify variant record"),
                        expected_keyed_record(*key, &payload)
                    );
                    assert_eq!(keyed.get_verified(*key), Some(payload));
                }
                let content = FileStore::open(&dir, 16).expect("child verify file store");
                assert_eq!(
                    content.get_verified(content_digest),
                    Some(CROSS_CONTENT_PAYLOAD.to_vec())
                );
            }
            other => panic!("unknown child phase {other}"),
        }
    }

    #[test]
    fn keyed_and_content_entries_reuse_and_invalidate_across_processes() {
        let tmp = TempDir::new("cross-process");
        let base = base_key();
        let content_digest = Digest::of(CROSS_CONTENT_PAYLOAD);
        let base_record = expected_keyed_record(base, CROSS_KEYED_PAYLOAD);
        let variants = changed_keys();
        for variant in &variants {
            assert_ne!(*variant, base);
        }

        assert_child_succeeds(tmp.path(), "write");
        assert_eq!(
            fs::read(tmp.path().join(format!("keyed-{}", base.to_hex())))
                .expect("parent sees child keyed record"),
            base_record
        );
        assert_eq!(
            fs::read(tmp.path().join(content_digest.to_hex())).expect("parent sees child entry"),
            CROSS_CONTENT_PAYLOAD
        );

        let before_reopen = snapshot_dir(tmp.path());
        assert_eq!(before_reopen.len(), 2);
        let mut store = KeyedStore::open(tmp.path(), 16).expect("parent open keyed store");
        let content = FileStore::open(tmp.path(), 16).expect("parent open file store");
        assert_eq!(store.get_verified(base), Some(CROSS_KEYED_PAYLOAD.to_vec()));
        assert_eq!(store.get(base), Some(CROSS_KEYED_PAYLOAD.to_vec()));
        assert_eq!(
            content.get_verified(content_digest),
            Some(CROSS_CONTENT_PAYLOAD.to_vec())
        );
        assert_eq!(
            snapshot_dir(tmp.path()),
            before_reopen,
            "reopening and reading must not rewrite entries"
        );

        for (index, key) in variants.iter().enumerate() {
            assert_eq!(store.get(*key), None);
            assert_eq!(store.get_verified(*key), None);
            let key_path = tmp.path().join(format!("keyed-{}", key.to_hex()));
            assert!(!key_path.exists());
            let payload = variant_payload(index);
            assert_eq!(
                store.put(*key, &payload),
                Digest::of(&payload),
                "variant {index} payload digest"
            );
            assert_eq!(store.get_verified(*key), Some(payload.clone()));
            assert_eq!(
                fs::read(&key_path).expect("parent variant record"),
                expected_keyed_record(*key, &payload)
            );
        }
        assert_eq!(store.get_verified(base), Some(CROSS_KEYED_PAYLOAD.to_vec()));
        assert_eq!(
            fs::read(tmp.path().join(format!("keyed-{}", base.to_hex())))
                .expect("base record survives variants"),
            base_record
        );
        assert_eq!(store.len(), 6);
        assert_eq!(
            content.get_verified(content_digest),
            Some(CROSS_CONTENT_PAYLOAD.to_vec())
        );

        let mut expected_names = vec![format!("keyed-{}", base.to_hex()), content_digest.to_hex()];
        expected_names.extend(variants.iter().map(|key| format!("keyed-{}", key.to_hex())));
        expected_names.sort_unstable();
        let names: Vec<String> = snapshot_dir(tmp.path())
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, expected_names);
        assert!(names.iter().all(|name| !name.starts_with(".tmp-")));

        let before_verify = snapshot_dir(tmp.path());
        assert_child_succeeds(tmp.path(), "verify");
        assert_eq!(
            snapshot_dir(tmp.path()),
            before_verify,
            "separate verify process must not rewrite entries"
        );
    }

    fn base_context() -> KeyContext {
        KeyContext::new(
            prelum_format::engine_hash(),
            Personality::PdfTeX,
            Digest::of(b"default options"),
            1_700_000_000,
            "linux-x86_64",
        )
    }

    fn context_key(context: &KeyContext) -> Digest {
        context.key(
            REPORT_ARTIFACT_DOMAIN,
            &[("source", b"document source"), ("initial", b"initial reports")],
        )
    }

    #[test]
    fn artifact_key_changes_for_schema_personality_options_date_and_machine() {
        let base = base_context();
        let base_key = context_key(&base);
        let mut variants = Vec::new();

        let mut schema = base.clone();
        schema.schema += 1;
        variants.push(schema);

        let mut personality = base.clone();
        personality.personality = Personality::XeTeX;
        variants.push(personality);

        let mut options = base.clone();
        options.options = Digest::of(b"other options");
        variants.push(options);

        let mut date = base.clone();
        date.date += 1;
        variants.push(date);

        let mut machine = base.clone();
        machine.machine.push_str("-other");
        variants.push(machine);

        for variant in &variants {
            let key = context_key(variant);
            assert_ne!(key, base_key);
            for seen in variants.iter().take_while(|seen| *seen != variant) {
                assert_ne!(key, context_key(seen));
            }
        }
    }

    #[test]
    fn document_state_artifacts_round_trip_and_reject_malformed_bytes() {
        let mut state = DocumentState::new();
        state.set("doc.aux", b"\\relax\n");
        state.set("doc.toc", b"");
        state.set("refs.bbl", b"binary\x00bytes");
        let encoded = encode_document_state(&state);
        let decoded = decode_document_state(&encoded).expect("decodes");
        assert_eq!(decoded.digest(), state.digest());
        assert_eq!(decoded.get("doc.aux"), Some(&b"\\relax\n"[..]));
        assert_eq!(decoded.get("doc.toc"), Some(&b""[..]));
        assert_eq!(decoded.get("refs.bbl"), Some(&b"binary\x00bytes"[..]));

        let empty = DocumentState::new();
        assert!(decode_document_state(&encode_document_state(&empty))
            .expect("empty state decodes")
            .is_empty());

        assert_eq!(decode_document_state(b""), None);
        assert_eq!(decode_document_state(b"BADMAGIC"), None);
        assert_eq!(decode_document_state(&encoded[..encoded.len() - 1]), None);
        assert_eq!(decode_document_state(&encoded[..8]), None);
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert_eq!(decode_document_state(&trailing), None);

        let mut invalid_utf8 = Vec::new();
        invalid_utf8.extend_from_slice(DOCUMENT_STATE_MAGIC);
        invalid_utf8.extend_from_slice(&1u32.to_le_bytes());
        invalid_utf8.extend_from_slice(&1u32.to_le_bytes());
        invalid_utf8.push(0xff);
        invalid_utf8.extend_from_slice(&0u64.to_le_bytes());
        assert_eq!(decode_document_state(&invalid_utf8), None);

        let mut duplicate = Vec::new();
        duplicate.extend_from_slice(DOCUMENT_STATE_MAGIC);
        duplicate.extend_from_slice(&2u32.to_le_bytes());
        for _ in 0..2 {
            duplicate.extend_from_slice(&1u32.to_le_bytes());
            duplicate.push(b'a');
            duplicate.extend_from_slice(&0u64.to_le_bytes());
        }
        assert_eq!(decode_document_state(&duplicate), None);
    }

    #[test]
    fn artifact_keys_invalidate_and_save_separate_entries_without_rewriting() {
        let tmp = TempDir::new("artifact-keys");
        let mut store = KeyedStore::open(tmp.path(), 16).expect("open store");
        let base = base_context();
        let base_key = context_key(&base);
        let state = {
            let mut state = DocumentState::new();
            state.set("doc.aux", b"\\relax\n");
            state
        };
        save_document_state(&mut store, base_key, &state);
        let base_entry = tmp.path().join(format!("keyed-{}", base_key.to_hex()));
        let base_bytes = fs::read(&base_entry).expect("base artifact");
        #[cfg(unix)]
        let base_inode = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&base_entry).expect("base metadata").ino()
        };

        save_document_state(&mut store, base_key, &state);
        assert_eq!(
            fs::read(&base_entry).expect("base artifact after repeat"),
            base_bytes
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&base_entry).expect("base metadata after repeat").ino(),
                base_inode,
                "saving identical bytes must not rewrite the entry"
            );
        }

        let mut variants = Vec::new();
        let mut schema = base.clone();
        schema.schema += 1;
        variants.push(schema);
        let mut personality = base.clone();
        personality.personality = Personality::XeTeX;
        variants.push(personality);
        let mut options = base.clone();
        options.options = Digest::of(b"changed options");
        variants.push(options);
        let mut date = base.clone();
        date.date += 1;
        variants.push(date);
        let mut machine = base.clone();
        machine.machine.push_str("-variant");
        variants.push(machine);

        for (index, variant) in variants.iter().enumerate() {
            let key = context_key(variant);
            assert_ne!(key, base_key);
            assert_eq!(load_document_state(&store, key), None);
            let mut variant_state = DocumentState::new();
            variant_state.set("doc.aux", format!("variant {index}").into_bytes());
            save_document_state(&mut store, key, &variant_state);
            assert_eq!(load_document_state(&store, key), Some(variant_state));
            let path = tmp.path().join(format!("keyed-{}", key.to_hex()));
            assert!(path.is_file(), "variant {index} has its own store entry");
        }
        assert_eq!(store.len(), 6);
        assert_eq!(
            fs::read(&base_entry).expect("base artifact survives variants"),
            base_bytes
        );
        assert_eq!(load_document_state(&store, base_key), Some(state));
    }
}
