//! Search model

use super::FileEntry;
use regex::Regex;
use rustmigemo::migemo::compact_dictionary::CompactDictionary;
use rustmigemo::migemo::compact_dictionary_builder;
use rustmigemo::migemo::query::query as migemo_query;
use rustmigemo::migemo::regex_generator::RegexOperator;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use std::time::SystemTime;
use tracing::debug;

const NORMAL_DICT_NAME: &str = "migemo-dict";
const COMPACT_DICT_NAME: &str = "migemo-compact-dict";

type CompactDictCache = HashMap<PathBuf, ((SystemTime, u64), Arc<Vec<u8>>)>;

/// Compact form of text dictionaries already converted in this process.
///
/// Converting the 5 MB text dictionary takes seconds, and every `AppState` (one
/// per test, one per session) loads the dictionary, so it is converted once per
/// file version (path + mtime + length).
fn compact_dict_cache() -> &'static Mutex<CompactDictCache> {
    static CACHE: OnceLock<Mutex<CompactDictCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Compact form of a text dictionary: from the in-process cache, else the
/// on-disk cache in `disk_dir`, else converted (and then cached in both).
fn compact_from_text(
    dict_path: &Path,
    dict_data: &[u8],
    disk_dir: Option<&Path>,
) -> Result<Arc<Vec<u8>>, String> {
    let stamp = std::fs::metadata(dict_path)
        .ok()
        .and_then(|m| Some((m.modified().ok()?, m.len())));
    if let Some(stamp) = stamp {
        let memory = compact_dict_cache().lock().ok().and_then(|cache| {
            let (cached_stamp, bytes) = cache.get(dict_path)?;
            (*cached_stamp == stamp).then(|| bytes.clone())
        });
        if let Some(bytes) = memory {
            return Ok(bytes);
        }
        if let Some(bytes) = disk_dir.and_then(|dir| read_disk_cache(dir, dict_path, stamp)) {
            return Ok(remember_compact(dict_path, stamp, bytes));
        }
    }

    // Startup is blank for the several seconds this takes, which looks like a hang.
    // stderr (stdout is reserved); the explicit \r\n is for raw mode.
    eprint!("rwf: converting the migemo dictionary (first run only, a few seconds) - please wait...\r\n");
    let entries = parse_text_dict(dict_data)
        .map_err(|e| format!("Failed to parse migemo dictionary {:?}: {}", dict_path, e))?;
    let bytes = compact_dictionary_builder::build(entries);
    eprint!("rwf: migemo dictionary ready.\r\n");
    let Some(stamp) = stamp else {
        return Ok(Arc::new(bytes));
    };
    if let Some(dir) = disk_dir {
        write_disk_cache(dir, dict_path, stamp, &bytes);
    }
    Ok(remember_compact(dict_path, stamp, bytes))
}

fn remember_compact(dict_path: &Path, stamp: (SystemTime, u64), bytes: Vec<u8>) -> Arc<Vec<u8>> {
    let bytes = Arc::new(bytes);
    if let Ok(mut cache) = compact_dict_cache().lock() {
        cache.insert(dict_path.to_path_buf(), (stamp, bytes.clone()));
    }
    bytes
}

const DISK_CACHE_MAGIC: &[u8; 8] = b"RWFMC1\0\0";
const DISK_CACHE_HEADER_LEN: usize = 8 + 8 + 4 + 8 + 8;

fn disk_cache_file(dir: &Path, dict_path: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    dict_path.hash(&mut hasher);
    dir.join(format!("{:016x}.compact", hasher.finish()))
}

/// Header fields identifying the source dictionary version: mtime (secs, nanos) and length.
fn stamp_fields(stamp: (SystemTime, u64)) -> Option<(u64, u32, u64)> {
    let since_epoch = stamp.0.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Some((since_epoch.as_secs(), since_epoch.subsec_nanos(), stamp.1))
}

/// Read the cached compact form; `None` on any mismatch or damage (a miss).
fn read_disk_cache(dir: &Path, dict_path: &Path, stamp: (SystemTime, u64)) -> Option<Vec<u8>> {
    let (secs, nanos, len) = stamp_fields(stamp)?;
    let data = std::fs::read(disk_cache_file(dir, dict_path)).ok()?;
    let header = data.get(..DISK_CACHE_HEADER_LEN)?;
    let mut expected = Vec::with_capacity(DISK_CACHE_HEADER_LEN);
    expected.extend_from_slice(DISK_CACHE_MAGIC);
    expected.extend_from_slice(&secs.to_le_bytes());
    expected.extend_from_slice(&nanos.to_le_bytes());
    expected.extend_from_slice(&len.to_le_bytes());
    if header[..expected.len()] != expected[..] {
        return None;
    }
    let payload = &data[DISK_CACHE_HEADER_LEN..];
    let payload_len = u64::from_le_bytes(header[DISK_CACHE_HEADER_LEN - 8..].try_into().ok()?);
    (payload.len() as u64 == payload_len && !payload.is_empty()).then(|| payload.to_vec())
}

/// Best-effort atomic write of the cache file; failures only cost a re-conversion.
fn write_disk_cache(dir: &Path, dict_path: &Path, stamp: (SystemTime, u64), bytes: &[u8]) {
    let Some((secs, nanos, len)) = stamp_fields(stamp) else {
        return;
    };
    let mut data = Vec::with_capacity(DISK_CACHE_HEADER_LEN + bytes.len());
    data.extend_from_slice(DISK_CACHE_MAGIC);
    data.extend_from_slice(&secs.to_le_bytes());
    data.extend_from_slice(&nanos.to_le_bytes());
    data.extend_from_slice(&len.to_le_bytes());
    data.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    data.extend_from_slice(bytes);

    let file = disk_cache_file(dir, dict_path);
    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
    let result = std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&tmp, &data))
        .and_then(|_| std::fs::rename(&tmp, &file));
    if let Err(e) = result {
        tracing::debug!("Migemo: could not write dictionary cache {:?}: {}", file, e);
        let _ = std::fs::remove_file(&tmp);
    }
}

/// A compact dictionary starts with a big-endian i32 edge count, so its first
/// byte is 0; the text dictionary starts with a comment or a hiragana key.
fn is_compact_dict(data: &[u8]) -> bool {
    data.first() == Some(&0)
}

/// Open a compact dictionary in rustmigemo without the out-of-bounds reads it makes
/// at the end of its bit vectors. `None`: the bytes are not a whole dictionary.
fn open_compact_dict(bytes: &[u8]) -> Option<CompactDictionary> {
    pad_compact_dict(bytes).map(|padded| CompactDictionary::new(&padded))
}

/// `bytes` with spare bits at the end of its three bit vectors.
///
/// rustmigemo (0.1.7) panics in two places near the end of a bit vector: stepping
/// down from the last node of a trie (typing on past the last, longest key) reads the
/// bit after it, and ranking a vector whose length is a multiple of 64 reads the word
/// after it. The second one hits real dictionaries, C/Migemo 1.8.0's `migemo-dict`
/// among them. Zeros after a trie describe childless nodes nothing points to, so no
/// answer changes.
fn pad_compact_dict(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len() + 32);
    let mut rest = bytes;
    // Key trie (1 byte per edge), then value trie (2 bytes per edge).
    for edge_size in [1, 2] {
        let edges = take_u32(&mut rest)?;
        out.extend(edges.to_be_bytes());
        out.extend(take(&mut rest, (edges as usize).checked_mul(edge_size)?)?);
        let (bits, words) = take_bit_vector(&mut rest)?;
        push_bit_vector(&mut out, bits, words, &[false, false]);
    }
    // The key-to-value mapping: a 0 per key node followed by a 1 per value. Its nodes
    // are counted on loading and each needs a bit after its 0, so it gets a whole
    // spare node, and only at the length that breaks.
    let (bits, words) = take_bit_vector(&mut rest)?;
    let spare: &[bool] = if bits.is_multiple_of(64) {
        &[false, true]
    } else {
        &[]
    };
    push_bit_vector(&mut out, bits, words, spare);
    let value_ids = take_u32(&mut rest)?;
    out.extend(value_ids.to_be_bytes());
    out.extend(take(&mut rest, (value_ids as usize).checked_mul(4)?)?);
    Some(out)
}

fn take<'a>(rest: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (taken, tail) = rest.split_at_checked(len)?;
    *rest = tail;
    Some(taken)
}

fn take_u32(rest: &mut &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(take(rest, 4)?.try_into().ok()?))
}

/// A bit vector's length in bits and its big-endian 64-bit words.
fn take_bit_vector(rest: &mut &[u8]) -> Option<(u32, Vec<u64>)> {
    let bits = take_u32(rest)?;
    let words = take(rest, (bits as usize).div_ceil(64) * 8)?
        .chunks_exact(8)
        .map(|word| word.iter().fold(0, |acc, &byte| acc << 8 | u64::from(byte)))
        .collect();
    Some((bits, words))
}

fn push_bit_vector(out: &mut Vec<u8>, bits: u32, mut words: Vec<u64>, spare: &[bool]) {
    let mut len = bits as usize;
    for &bit in spare {
        if len.is_multiple_of(64) {
            words.push(0);
        }
        if bit {
            words[len / 64] |= 1 << (len % 64);
        }
        len += 1;
    }
    out.extend((len as u32).to_be_bytes());
    out.extend(words.iter().flat_map(|word| word.to_be_bytes()));
}

/// Whether `rustmigemo`'s compact-dictionary builder can encode this key
/// (ASCII, hiragana, long-vowel mark). The builder prints skipped words to
/// stdout, which is reserved, so unsupported keys are dropped here first.
fn is_encodable_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| matches!(c, '\u{20}'..='\u{7e}' | '\u{3041}'..='\u{3096}' | '\u{30fc}'))
}

/// Parse the C/Migemo text dictionary (`key<TAB>value<TAB>value...`, `;` comments).
fn parse_text_dict(data: &[u8]) -> Result<HashMap<String, Vec<String>>, String> {
    let text = std::str::from_utf8(data).map_err(|_| "not valid UTF-8".to_string())?;
    let mut entries: HashMap<String, Vec<String>> = HashMap::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let mut fields = line.split('\t');
        let key = fields.next().unwrap_or_default();
        if !is_encodable_key(key) {
            continue;
        }
        let values: Vec<String> = fields
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect();
        if !values.is_empty() {
            entries.entry(key.to_string()).or_default().extend(values);
        }
    }
    if entries.is_empty() {
        return Err("no dictionary entries".to_string());
    }
    Ok(entries)
}

/// Paths searched for a migemo dictionary, in priority order (plan/8.10 §3):
///
/// 1. the configured path, then `RWF_MIGEMO_DICT` (a file, or a directory
///    holding the dictionary — its `utf-8/` subdirectory first);
/// 2. every known location for the normal dictionary (`migemo-dict`);
/// 3. every known location for the compact dictionary (`migemo-compact-dict`),
///    which only the built-in engine reads, and only when no normal one loads.
///
/// Nothing is relative to the current directory: where rwf was started from
/// must not change (or hijack) the dictionary.
fn migemo_dict_candidates(
    config_path: Option<&str>,
    env_path: Option<&str>,
    config_dir: Option<&Path>,
    exe_dir: Option<&Path>,
    home_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    for explicit in [config_path, env_path].into_iter().flatten() {
        let path = PathBuf::from(explicit);
        if path.is_dir() {
            for name in [NORMAL_DICT_NAME, COMPACT_DICT_NAME] {
                candidates.push(path.join("utf-8").join(name));
                candidates.push(path.join(name));
            }
        } else {
            candidates.push(path);
        }
    }

    let mut bases: Vec<PathBuf> = Vec::new();
    // The rwf settings folder: %APPDATA%\rwf\dict, ~/.config/rwf/dict, ...
    if let Some(dir) = config_dir {
        bases.push(dir.join("rwf").join("dict"));
    }
    if let Some(dir) = exe_dir {
        bases.push(dir.join("dict"));
    }
    if let Some(home) = home_dir {
        bases.push(home.join(".migemo"));
        bases.push(home.join(".config").join("migemo"));
    }
    // Package locations: Debian/Ubuntu `cmigemo-common`, source installs, Homebrew.
    #[cfg(not(windows))]
    for system in [
        "/usr/share/cmigemo",
        "/usr/share/migemo",
        "/usr/local/share/cmigemo",
        "/usr/local/share/migemo",
        "/opt/homebrew/share/migemo",
    ] {
        bases.push(PathBuf::from(system));
    }
    // C/Migemo's output is in the dictionary's encoding and only UTF-8 is usable,
    // so a distribution's `utf-8/` subdirectory comes before its root.
    let dirs: Vec<PathBuf> = bases
        .iter()
        .flat_map(|base| [base.join("utf-8"), base.clone()])
        .collect();

    for name in [NORMAL_DICT_NAME, COMPACT_DICT_NAME] {
        candidates.extend(dirs.iter().map(|d| d.join(name)));
    }
    candidates
}

/// Paths tried for C/Migemo's shared library, in priority order (plan/8.10 §4).
///
/// A configured path (`Search.MigemoLibrary`, else `RWF_MIGEMO_LIBRARY`) is the
/// only candidate. Otherwise: next to the executable, the rwf settings folder,
/// then package locations. Never the current directory or `PATH`: the library
/// is only ever loaded by absolute path.
fn migemo_library_candidates(
    config_path: Option<&str>,
    env_path: Option<&str>,
    config_dir: Option<&Path>,
    exe_dir: Option<&Path>,
) -> Vec<PathBuf> {
    if let Some(explicit) = [config_path, env_path]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
    {
        return vec![PathBuf::from(explicit)];
    }
    let name = rwf_cmigemo::LIBRARY_FILE_NAME;
    let mut candidates = Vec::new();
    if let Some(dir) = exe_dir {
        candidates.push(dir.join(name));
    }
    if let Some(dir) = config_dir {
        candidates.push(dir.join("rwf").join(name));
    }
    #[cfg(not(windows))]
    for system in [
        "/usr/lib/x86_64-linux-gnu/libmigemo.so.1", // Debian / Ubuntu `libmigemo1`
        "/usr/lib/aarch64-linux-gnu/libmigemo.so.1",
        "/usr/lib64/libmigemo.so.1",
        "/usr/lib/libmigemo.so.1",
        "/usr/local/lib/libmigemo.so.1", // source install
        "/usr/local/lib/libmigemo.dylib",
        "/opt/homebrew/lib/libmigemo.dylib", // Homebrew `cmigemo`
    ] {
        candidates.push(PathBuf::from(system));
    }
    candidates
}

/// Characters C/Migemo before 1.8.0 copies into its output without escaping
/// (plan/8.10 §5): with such a library, a query containing one is matched as
/// plain text instead. Libraries with `migemo_set_escape_chars` escape them.
const LIBRARY_UNSAFE_CHARS: &[char] = &[
    '\\', '^', '$', '|', '?', '*', '+', '(', ')', '[', ']', '{', '}',
];

type SharedLibraryMigemo = Arc<Mutex<rwf_cmigemo::Migemo>>;
type LibraryMigemoCache =
    HashMap<(PathBuf, PathBuf), (Option<(SystemTime, u64)>, SharedLibraryMigemo)>;

/// C/Migemo objects already opened in this process, by (library, dictionary).
///
/// Every `AppState` (one per test, one per session) loads migemo, and opening
/// the 5 MB dictionary takes about a quarter of a second.
fn library_migemo_cache() -> &'static Mutex<LibraryMigemoCache> {
    static CACHE: OnceLock<Mutex<LibraryMigemoCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Open C/Migemo (or reuse an open one) and check that it produces patterns
/// Rust's `regex` accepts — which also rejects a non-UTF-8 dictionary.
fn open_library_migemo(library: &Path, dict: &Path) -> Result<SharedLibraryMigemo, String> {
    let key = (library.to_path_buf(), dict.to_path_buf());
    let stamp = file_stamp(dict);
    if let Ok(cache) = library_migemo_cache().lock() {
        if let Some((cached_stamp, migemo)) = cache.get(&key) {
            if *cached_stamp == stamp {
                return Ok(migemo.clone());
            }
        }
    }
    let migemo = rwf_cmigemo::Migemo::open(library, dict).map_err(|e| e.to_string())?;
    let probe = migemo.query("nihon").map_err(|e| e.to_string())?;
    Regex::new(&probe).map_err(|e| format!("C/Migemo produced an unusable pattern: {e}"))?;
    let shared = Arc::new(Mutex::new(migemo));
    if let Ok(mut cache) = library_migemo_cache().lock() {
        cache.insert(key, (stamp, shared.clone()));
    }
    Ok(shared)
}

/// Whether `path` holds a compact dictionary (which C/Migemo cannot read).
fn file_is_compact_dict(path: &Path) -> bool {
    let mut first = [0u8; 1];
    std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut first))
        .is_ok_and(|n| n == 1 && is_compact_dict(&first))
}

/// Which implementation turns romaji into a regex (plan/8.10 §2).
enum MigemoEngine {
    /// C/Migemo's shared library (`migemo.dll` / `libmigemo.so.1`).
    Library(SharedLibraryMigemo),
    /// The built-in `rustmigemo`.
    Builtin(Box<CompactDictionary>),
}

impl std::fmt::Debug for MigemoEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Library(m) => f.debug_tuple("Library").field(m).finish(),
            Self::Builtin(_) => f.write_str("Builtin"),
        }
    }
}

/// Search state
#[derive(Debug)]
pub struct SearchModel {
    pub query: String,
    pub results: Vec<FileEntry>,
    pub history: Vec<String>,
    pub current_index: Option<usize>,
    pub case_sensitive: bool,
    pub use_regex: bool,
    pub use_migemo: bool,
    pub include_pattern: Option<String>,
    pub exclude_pattern: Option<String>,
    migemo_engine: Option<MigemoEngine>,
    migemo_cache: RefCell<HashMap<String, Regex>>,
    migemo_dict_path: Option<String>,
    /// Where converted text dictionaries are cached. Only
    /// [`Self::load_migemo_dict_auto`] sets it, so tests never write to the
    /// user's cache folder.
    migemo_disk_cache: Option<PathBuf>,
}

impl Default for SearchModel {
    fn default() -> Self {
        Self::new()
    }
}

/// Log every candidate path in search order, so the log shows exactly which
/// files were looked for (plan/8.10 §3–4).
fn log_migemo_candidates(kind: &str, paths: &[PathBuf]) {
    if paths.is_empty() {
        tracing::info!("Migemo: no {kind} candidates");
    }
    for path in paths {
        let state = if path.is_file() { "found" } else { "not found" };
        tracing::info!("Migemo: {kind} {path:?} — {state}");
    }
}

impl SearchModel {
    /// Create a new empty search model
    pub fn new() -> Self {
        Self {
            query: String::new(),
            results: Vec::new(),
            history: Vec::new(),
            current_index: None,
            case_sensitive: false,
            use_regex: false,
            use_migemo: false,
            include_pattern: None,
            exclude_pattern: None,
            migemo_engine: None,
            migemo_cache: RefCell::new(HashMap::new()),
            migemo_dict_path: None,
            migemo_disk_cache: None,
        }
    }

    /// Load a migemo dictionary from file into the built-in engine.
    ///
    /// Accepts both the normal text dictionary (`migemo-dict`, UTF-8) and the
    /// rustmigemo compact dictionary (`migemo-compact-dict`); the format is
    /// detected from the content.
    pub fn load_migemo_dict(&mut self, dict_path: &Path) -> Result<(), String> {
        let dict_data = std::fs::read(dict_path).map_err(|e| {
            format!(
                "Failed to read migemo dictionary from {:?}: {}",
                dict_path, e
            )
        })?;

        let compact = if is_compact_dict(&dict_data) {
            dict_data
        } else {
            compact_from_text(dict_path, &dict_data, self.migemo_disk_cache.as_deref())?.to_vec()
        };

        let dict = open_compact_dict(&compact)
            .ok_or_else(|| format!("Migemo dictionary {dict_path:?} is truncated or damaged"))?;
        self.migemo_engine = Some(MigemoEngine::Builtin(Box::new(dict)));
        self.migemo_dict_path = Some(dict_path.to_string_lossy().to_string());
        // Clear cache when dictionary changes
        self.migemo_cache.borrow_mut().clear();
        Ok(())
    }

    /// Set up migemo from the usual places: C/Migemo's library when one is found
    /// and works with the dictionary, else the built-in engine (plan/8.10 §2).
    ///
    /// `dict_path` / `library_path` are `Search.DictPath` / `Search.MigemoLibrary`.
    /// See [`migemo_dict_candidates`] and [`migemo_library_candidates`] for the order.
    pub fn load_migemo_dict_auto(
        &mut self,
        dict_path: Option<&str>,
        library_path: Option<&str>,
    ) -> Result<(), String> {
        self.migemo_disk_cache = dirs::cache_dir().map(|d| d.join("rwf").join("migemo"));
        let config_dir = dirs::config_dir();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let env_dict = std::env::var("RWF_MIGEMO_DICT").ok();
        let env_library = std::env::var("RWF_MIGEMO_LIBRARY").ok();
        let dicts = migemo_dict_candidates(
            dict_path,
            env_dict.as_deref(),
            config_dir.as_deref(),
            exe_dir.as_deref(),
            dirs::home_dir().as_deref(),
        );
        let libraries = migemo_library_candidates(
            library_path,
            env_library.as_deref(),
            config_dir.as_deref(),
            exe_dir.as_deref(),
        );
        self.load_first_migemo(&dicts, &libraries)
    }

    /// C/Migemo from the first library that works with the first text dictionary,
    /// else the built-in engine with the first dictionary that loads.
    fn load_first_migemo(
        &mut self,
        dicts: &[PathBuf],
        libraries: &[PathBuf],
    ) -> Result<(), String> {
        log_migemo_candidates("dictionary", dicts);
        log_migemo_candidates("library", libraries);
        match self.load_library_migemo(dicts, libraries) {
            Ok(()) => Ok(()),
            Err(reason) => {
                tracing::info!("Migemo: using the built-in engine ({reason})");
                self.load_first_migemo_dict(dicts)
            }
        }
    }

    fn load_library_migemo(
        &mut self,
        dicts: &[PathBuf],
        libraries: &[PathBuf],
    ) -> Result<(), String> {
        let found: Vec<&PathBuf> = libraries.iter().filter(|p| p.is_file()).collect();
        if found.is_empty() {
            return Err(format!("no C/Migemo library at {libraries:?}"));
        }
        let dict = dicts
            .iter()
            .find(|p| p.is_file() && !file_is_compact_dict(p))
            .ok_or("C/Migemo needs a text dictionary (migemo-dict); none was found")?;
        let mut last = String::new();
        for library in found {
            match open_library_migemo(library, dict) {
                Ok(migemo) => {
                    let escapes = migemo
                        .lock()
                        .map(|m| m.escapes_metacharacters())
                        .unwrap_or(false);
                    tracing::info!(
                        "Migemo: C/Migemo {library:?} with dictionary {dict:?} ({})",
                        if escapes {
                            "escapes regex metacharacters"
                        } else {
                            "no migemo_set_escape_chars: queries with regex metacharacters match as plain text"
                        }
                    );
                    self.migemo_engine = Some(MigemoEngine::Library(migemo));
                    self.migemo_dict_path = Some(dict.to_string_lossy().to_string());
                    self.migemo_cache.borrow_mut().clear();
                    return Ok(());
                }
                Err(e) => {
                    tracing::info!("Migemo: C/Migemo {library:?} is not usable: {e}");
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// Load the first candidate that exists and loads into the built-in engine.
    fn load_first_migemo_dict(&mut self, candidates: &[PathBuf]) -> Result<(), String> {
        for path in candidates {
            if path.is_file() {
                match self.load_migemo_dict(path) {
                    Ok(_) => {
                        tracing::info!("Migemo dictionary loaded from {:?}", path);
                        return Ok(());
                    }
                    Err(e) => {
                        tracing::warn!("Migemo: failed to load {:?}: {}", path, e);
                    }
                }
            }
        }

        Err("Migemo dictionary not found in any of the searched paths".to_string())
    }

    /// Check if migemo dictionary is loaded
    pub fn is_migemo_dict_loaded(&self) -> bool {
        self.migemo_engine.is_some()
    }

    /// Which engine is in use, for the version line: `"C/Migemo <library>"` or
    /// `"built-in"`; `None` when migemo is not loaded.
    pub fn migemo_engine_label(&self) -> Option<String> {
        Some(match self.migemo_engine.as_ref()? {
            MigemoEngine::Library(m) => match m.lock() {
                Ok(m) => format!("C/Migemo {}", m.library_path().display()),
                Err(_) => "C/Migemo".to_string(),
            },
            MigemoEngine::Builtin(_) => "built-in".to_string(),
        })
    }

    /// The migemo regex for `query` (with `(?i)` unless `case_sensitive`), or
    /// `None` when no engine is loaded or the query is matched as plain text.
    fn migemo_pattern(&self, query: &str, case_sensitive: bool) -> Option<String> {
        let pattern = match self.migemo_engine.as_ref()? {
            MigemoEngine::Builtin(dict) => {
                migemo_query(query.to_string(), dict, &RegexOperator::Default)
            }
            MigemoEngine::Library(migemo) => {
                let migemo = migemo.lock().ok()?;
                if !migemo.escapes_metacharacters() && query.contains(LIBRARY_UNSAFE_CHARS) {
                    return None;
                }
                let pattern = migemo
                    .query(query)
                    .map_err(|e| debug!("C/Migemo query {:?} failed: {}", query, e))
                    .ok()?;
                if Regex::new(&pattern).is_err() {
                    debug!(
                        "C/Migemo pattern for {:?} does not compile: {}",
                        query, pattern
                    );
                    return None;
                }
                pattern
            }
        };
        Some(if case_sensitive {
            pattern
        } else {
            format!("(?i){}", pattern)
        })
    }

    /// Get current migemo dictionary path
    pub fn migemo_dict_path(&self) -> Option<&str> {
        self.migemo_dict_path.as_deref()
    }

    /// Build a migemo regex pattern for the given query. Returns None if migemo
    /// is not available or the query should be matched as plain text.
    pub fn get_migemo_regex(&self, query: &str, case_sensitive: bool) -> Option<String> {
        if !self.use_migemo {
            return None;
        }
        self.migemo_pattern(query, case_sensitive)
    }

    /// Start a new search with the given query
    pub fn start_search(&mut self, query: String) {
        self.query = query.clone();
        self.add_to_history(query);
        self.results.clear();
        self.current_index = None;
    }

    /// Find next matching index starting from the given index (inclusive)
    pub fn find_next_index(
        &self,
        entries: &[FileEntry],
        start_index: usize,
        query: &str,
    ) -> Option<usize> {
        if query.is_empty() || entries.is_empty() {
            return None;
        }

        for i in 0..entries.len() {
            let idx = (start_index + i) % entries.len();
            if self.matches_pattern(&entries[idx], query) {
                return Some(idx);
            }
        }
        None
    }

    /// Find previous matching index starting from the given index (inclusive)
    pub fn find_prev_index(
        &self,
        entries: &[FileEntry],
        start_index: usize,
        query: &str,
    ) -> Option<usize> {
        if query.is_empty() || entries.is_empty() {
            return None;
        }

        for i in 0..entries.len() {
            let idx = if start_index >= i {
                start_index - i
            } else {
                entries.len().saturating_sub(i.saturating_sub(start_index))
            };
            if idx < entries.len() && self.matches_pattern(&entries[idx], query) {
                return Some(idx);
            }
        }
        None
    }

    /// Select the next search result
    pub fn next_result(&mut self) {
        if self.results.is_empty() {
            return;
        }
        self.current_index = Some(match self.current_index {
            Some(idx) => (idx + 1) % self.results.len(),
            None => 0,
        });
    }

    /// Select the previous search result
    pub fn prev_result(&mut self) {
        if self.results.is_empty() {
            return;
        }
        self.current_index = Some(match self.current_index {
            Some(idx) => {
                if idx == 0 {
                    self.results.len() - 1
                } else {
                    idx - 1
                }
            }
            None => self.results.len() - 1,
        });
    }

    /// Clear current search state
    pub fn clear(&mut self) {
        self.query.clear();
        self.results.clear();
        self.current_index = None;
    }

    /// Add query to history
    pub fn add_to_history(&mut self, query: String) {
        if !query.is_empty() && !self.history.contains(&query) {
            self.history.push(query);
            if self.history.len() > 50 {
                self.history.remove(0);
            }
        }
    }

    /// Parse query to extract include/exclude patterns
    pub fn parse_query(&mut self, query: &str) {
        if let Some(colon_pos) = query.find(':') {
            let include = query[..colon_pos].to_string();
            let exclude = query[colon_pos + 1..].to_string();
            self.include_pattern = if include.is_empty() {
                None
            } else {
                Some(include)
            };
            self.exclude_pattern = if exclude.is_empty() {
                None
            } else {
                Some(exclude)
            };
        } else {
            self.include_pattern = if query.is_empty() {
                None
            } else {
                Some(query.to_string())
            };
            self.exclude_pattern = None;
        }
    }

    /// Check if entry matches current query
    pub fn matches(&self, entry: &FileEntry) -> bool {
        if self.query.is_empty() {
            return true;
        }
        let (include, exclude) = if let Some(colon_pos) = self.query.find(':') {
            (
                Some(&self.query[..colon_pos]),
                Some(&self.query[colon_pos + 1..]),
            )
        } else {
            (Some(self.query.as_str()), None)
        };

        let include_match = include.is_none_or(|p| p.is_empty() || self.matches_pattern(entry, p));
        let exclude_match =
            exclude.is_some_and(|p| !p.is_empty() && self.matches_pattern(entry, p));
        include_match && !exclude_match
    }

    /// Check if entry matches a single pattern
    pub fn matches_pattern(&self, entry: &FileEntry, pattern: &str) -> bool {
        if let Some(stripped) = pattern.strip_prefix('/') {
            if let Some(end_pos) = stripped.rfind('/') {
                let regex_pattern = &stripped[..end_pos];
                let case_insensitive = pattern.ends_with("/i");
                return self.matches_regex(entry, regex_pattern, case_insensitive);
            }
        }

        if self.use_migemo && self.migemo_engine.is_some() {
            return self.matches_migemo(entry, pattern);
        }

        if self.use_regex {
            return self.matches_regex(entry, pattern, !self.case_sensitive);
        }

        self.matches_wildcard(entry, pattern)
    }

    /// Match using migemo (Japanese romaji search)
    fn matches_migemo(&self, entry: &FileEntry, pattern: &str) -> bool {
        let mut cache = self.migemo_cache.borrow_mut();

        // Cache key includes case sensitivity
        let cache_key = format!("{}:{}", self.case_sensitive, pattern);
        if let Some(re) = cache.get(&cache_key) {
            return re.is_match(&entry.name);
        }

        let t0 = Instant::now();
        if let Some(final_pattern) = self.migemo_pattern(pattern, self.case_sensitive) {
            if let Ok(re) = Regex::new(&final_pattern) {
                let gen_elapsed = t0.elapsed();
                if gen_elapsed.as_millis() > 50 {
                    debug!(
                        "migemo regex generation for \"{}\" took {} ms",
                        pattern,
                        gen_elapsed.as_millis()
                    );
                }
                if cache.len() >= 100 {
                    if let Some(key) = cache.keys().next().cloned() {
                        cache.remove(&key);
                    }
                }
                let res = re.is_match(&entry.name);
                cache.insert(cache_key, re);
                return res;
            }
        }

        if self.case_sensitive {
            entry.name.contains(pattern)
        } else {
            entry.name.to_lowercase().contains(&pattern.to_lowercase())
        }
    }

    fn matches_regex(&self, entry: &FileEntry, pattern: &str, case_insensitive: bool) -> bool {
        let regex_str = if case_insensitive {
            format!("(?i){}", pattern)
        } else {
            pattern.to_string()
        };
        Regex::new(&regex_str).is_ok_and(|re| re.is_match(&entry.name))
    }

    fn matches_wildcard(&self, entry: &FileEntry, pattern: &str) -> bool {
        if pattern.contains('*') || pattern.contains('?') {
            let anchored = format!("^{}$", wildcard_to_regex(pattern));
            let re = if self.case_sensitive {
                Regex::new(&anchored)
            } else {
                Regex::new(&format!("(?i){}", anchored))
            };
            re.is_ok_and(|re| re.is_match(&entry.name))
        } else if self.case_sensitive {
            entry.name.contains(pattern)
        } else {
            entry.name.to_lowercase().contains(&pattern.to_lowercase())
        }
    }

    /// Filter entries against the current query and update results
    pub fn filter_entries(&mut self, entries: &[FileEntry]) {
        self.results = entries
            .iter()
            .filter(|e| self.matches(e))
            .cloned()
            .collect();
        if self.results.is_empty() {
            self.current_index = None;
        } else if self
            .current_index
            .is_none_or(|idx| idx >= self.results.len())
        {
            self.current_index = Some(0);
        }
    }

    /// Whether `text` contains every space-separated token of `query`, using
    /// migemo when enabled. An empty or blank query matches everything.
    pub fn matches_query(&self, text: &str, query: &str) -> bool {
        query
            .split_whitespace()
            .all(|token| self.path_matches_token(text, token))
    }

    /// The candidate paths that [`Self::matches_query`] accepts.
    pub fn filter_paths(&self, candidates: &[String], query: &str) -> Vec<String> {
        candidates
            .iter()
            .filter(|path| self.matches_query(path, query))
            .cloned()
            .collect()
    }

    fn path_matches_token(&self, path: &str, token: &str) -> bool {
        if self.use_migemo && self.migemo_engine.is_some() {
            let mut cache = self.migemo_cache.borrow_mut();
            let cache_key = format!("p:{}:{}", self.case_sensitive, token);
            if let Some(re) = cache.get(&cache_key) {
                return re.is_match(path);
            }
            if let Some(final_pattern) = self.migemo_pattern(token, self.case_sensitive) {
                if let Ok(re) = Regex::new(&final_pattern) {
                    let result = re.is_match(path);
                    if cache.len() >= 100 {
                        if let Some(key) = cache.keys().next().cloned() {
                            cache.remove(&key);
                        }
                    }
                    cache.insert(cache_key, re);
                    return result;
                }
            }
        }
        if self.case_sensitive {
            path.contains(token)
        } else {
            path.to_lowercase().contains(&token.to_lowercase())
        }
    }

    /// Get the currently selected search result, if any
    pub fn current_result(&self) -> Option<&FileEntry> {
        self.current_index.and_then(|idx| self.results.get(idx))
    }

    /// Find byte ranges of query matches in a filename, for highlighting.
    /// Currently unimplemented (always returns empty) — no callers rely on it yet.
    pub fn find_match_ranges(&self, _filename: &str) -> Vec<(usize, usize)> {
        vec![]
    }
}

fn wildcard_to_regex(pattern: &str) -> String {
    let mut regex = String::from("");
    for ch in pattern.chars() {
        match ch {
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '.' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\' => {
                regex.push('\\');
                regex.push(ch);
            }
            _ => regex.push(ch),
        }
    }
    regex
}

#[cfg(test)]
mod migemo_dict_tests {
    use super::*;
    use std::fs;

    const TEXT_DICT: &str = ";; test dictionary\nにほん\t日本\t二本\nけんさく\t検索\n";

    fn write_normal(dir: &Path) -> PathBuf {
        let path = dir.join(NORMAL_DICT_NAME);
        fs::write(&path, TEXT_DICT).unwrap();
        path
    }

    fn write_compact(dir: &Path) -> PathBuf {
        let entries = parse_text_dict(TEXT_DICT.as_bytes()).unwrap();
        let path = dir.join(COMPACT_DICT_NAME);
        fs::write(&path, compact_dictionary_builder::build(entries)).unwrap();
        path
    }

    fn loaded_path(candidates: &[PathBuf]) -> Result<String, String> {
        let mut search = SearchModel::new();
        search.load_first_migemo_dict(candidates)?;
        Ok(search.migemo_dict_path().unwrap().to_string())
    }

    #[test]
    fn normal_dict_wins_over_compact() {
        let normal_dir = tempfile::tempdir().unwrap();
        let compact_dir = tempfile::tempdir().unwrap();
        let normal = write_normal(normal_dir.path());
        let compact = write_compact(compact_dir.path());

        let candidates = [normal.clone(), compact];
        assert_eq!(loaded_path(&candidates).unwrap(), normal.to_string_lossy());
    }

    #[test]
    fn compact_used_when_only_compact_exists() {
        let dir = tempfile::tempdir().unwrap();
        let compact = write_compact(dir.path());
        let candidates = [dir.path().join(NORMAL_DICT_NAME), compact.clone()];
        assert_eq!(loaded_path(&candidates).unwrap(), compact.to_string_lossy());
    }

    #[test]
    fn compact_used_when_normal_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(NORMAL_DICT_NAME), [0xff, 0xfe, b'x']).unwrap();
        let compact_dir = tempfile::tempdir().unwrap();
        let compact = write_compact(compact_dir.path());
        let candidates = [dir.path().join(NORMAL_DICT_NAME), compact.clone()];
        assert_eq!(loaded_path(&candidates).unwrap(), compact.to_string_lossy());
    }

    #[test]
    fn neither_dict_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let candidates = [
            dir.path().join(NORMAL_DICT_NAME),
            dir.path().join(COMPACT_DICT_NAME),
        ];
        assert!(loaded_path(&candidates).is_err());
    }

    #[test]
    fn both_formats_produce_working_queries() {
        for write in [write_normal, write_compact] {
            let dir = tempfile::tempdir().unwrap();
            let path = write(dir.path());
            let mut search = SearchModel::new();
            search.load_migemo_dict(&path).unwrap();
            search.use_migemo = true;
            let pattern = search.get_migemo_regex("nihon", true).unwrap();
            let re = Regex::new(&pattern).unwrap();
            assert!(re.is_match("日本"), "{path:?}: {pattern}");
        }
    }

    /// Every key of `dict`, alone and with one more character, must give a pattern
    /// instead of panicking inside rustmigemo.
    fn query_every_key(dict: &CompactDictionary, keys: &[String]) {
        for key in keys {
            for tail in ["", "あ", "ん", "a"] {
                migemo_query(format!("{key}{tail}"), dict, &RegexOperator::Default);
            }
        }
    }

    /// rustmigemo reads past the end of its bit vectors at the last node of a trie,
    /// and at any vector whose length is a multiple of 64 bits. Growing a dictionary
    /// key by key walks through all those lengths.
    #[test]
    fn small_dictionaries_answer_every_key_without_panicking() {
        let kana: Vec<char> = ('\u{3041}'..='\u{3096}').collect();
        for words in 1..=70usize {
            let keys: Vec<String> = (0..words)
                .map(|i| {
                    [kana[i % 7], kana[i / 7 + 20], kana[i % 80]]
                        .iter()
                        .collect()
                })
                .collect();
            let entries = keys
                .iter()
                .enumerate()
                .map(|(i, k)| (k.clone(), vec![format!("語{i}"); i % 3 + 1]))
                .collect();
            let bytes = compact_dictionary_builder::build(entries);
            query_every_key(&open_compact_dict(&bytes).unwrap(), &keys);
        }
    }

    #[test]
    fn typing_kensaku_on_a_one_word_dictionary_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NORMAL_DICT_NAME);
        fs::write(&path, "けんさく\t検索\n").unwrap();
        let mut search = SearchModel::new();
        search.load_migemo_dict(&path).unwrap();
        search.use_migemo = true;
        for query in [
            "k", "ke", "ken", "kens", "kensa", "kensak", "kensaku", "kensakua",
        ] {
            let pattern = search.get_migemo_regex(query, false).unwrap();
            let expected = query != "kensakua";
            assert_eq!(
                Regex::new(&pattern).unwrap().is_match("検索.txt"),
                expected,
                "{query}: {pattern}"
            );
        }
    }

    #[test]
    fn a_truncated_compact_dictionary_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_compact(dir.path());
        let bytes = fs::read(&path).unwrap();
        for len in 1..bytes.len() {
            fs::write(&path, &bytes[..len]).unwrap();
            assert!(
                SearchModel::new().load_migemo_dict(&path).is_err(),
                "{len} of {} bytes",
                bytes.len()
            );
        }
    }

    /// The same check against a real dictionary: `RWF_TEST_MIGEMO_DICT=<migemo-dict>`.
    #[test]
    #[ignore = "needs a real migemo-dict (RWF_TEST_MIGEMO_DICT)"]
    fn real_dictionary_answers_its_longest_keys_without_panicking() {
        let path = std::env::var("RWF_TEST_MIGEMO_DICT").expect("RWF_TEST_MIGEMO_DICT");
        let entries = parse_text_dict(&fs::read(path).unwrap()).unwrap();
        let mut keys: Vec<String> = entries.keys().cloned().collect();
        keys.sort_by_key(|k| std::cmp::Reverse(k.chars().count()));
        keys.truncate(300);
        let bytes = compact_dictionary_builder::build(entries);
        query_every_key(&open_compact_dict(&bytes).unwrap(), &keys);
    }

    #[test]
    fn candidates_list_every_normal_path_before_any_compact_path() {
        let config = tempfile::tempdir().unwrap();
        let exe = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let candidates = migemo_dict_candidates(
            None,
            None,
            Some(config.path()),
            Some(exe.path()),
            Some(home.path()),
        );
        let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().to_string();
        let first_compact = candidates
            .iter()
            .position(|p| name(p) == COMPACT_DICT_NAME)
            .unwrap();
        assert!(first_compact > 0);
        assert!(candidates[..first_compact]
            .iter()
            .all(|p| name(p) == NORMAL_DICT_NAME));
        assert!(candidates[first_compact..]
            .iter()
            .all(|p| name(p) == COMPACT_DICT_NAME));
    }

    #[test]
    fn candidates_start_with_the_settings_folder_utf8_on_every_platform() {
        let config = tempfile::tempdir().unwrap();
        let exe = tempfile::tempdir().unwrap();
        let candidates =
            migemo_dict_candidates(None, None, Some(config.path()), Some(exe.path()), None);
        let dict = config.path().join("rwf").join("dict");
        assert_eq!(candidates[0], dict.join("utf-8").join(NORMAL_DICT_NAME));
        assert_eq!(candidates[1], dict.join(NORMAL_DICT_NAME));
        assert_eq!(
            candidates[2],
            exe.path().join("dict").join("utf-8").join(NORMAL_DICT_NAME)
        );
    }

    #[test]
    fn candidates_never_depend_on_the_current_directory() {
        let (config, exe, home) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let (config, exe, home) = (Some(config.path()), Some(exe.path()), Some(home.path()));
        let candidates = migemo_dict_candidates(None, None, config, exe, home);
        assert!(
            candidates.iter().all(|p| p.is_absolute()),
            "relative candidate in {candidates:?}"
        );
        let libraries = migemo_library_candidates(None, None, config, exe);
        assert!(
            libraries.iter().all(|p| p.is_absolute()),
            "relative candidate in {libraries:?}"
        );
    }

    #[test]
    fn explicit_path_comes_first_and_directory_prefers_utf8_normal() {
        let dir = tempfile::tempdir().unwrap();
        let candidates =
            migemo_dict_candidates(Some(dir.path().to_str().unwrap()), None, None, None, None);
        assert_eq!(
            candidates[0],
            dir.path().join("utf-8").join(NORMAL_DICT_NAME)
        );
        assert_eq!(candidates[1], dir.path().join(NORMAL_DICT_NAME));

        let file = dir.path().join("custom");
        let candidates = migemo_dict_candidates(file.to_str(), None, None, None, None);
        assert_eq!(candidates[0], file);
    }

    #[test]
    fn configured_library_is_the_only_library_candidate() {
        let config = tempfile::tempdir().unwrap();
        let only = migemo_library_candidates(
            Some("X:/m/migemo.dll"),
            Some("env.dll"),
            Some(config.path()),
            None,
        );
        assert_eq!(only, vec![PathBuf::from("X:/m/migemo.dll")]);
        let env = migemo_library_candidates(Some("  "), Some("env.dll"), None, None);
        assert_eq!(env, vec![PathBuf::from("env.dll")]);

        let exe = tempfile::tempdir().unwrap();
        let defaults = migemo_library_candidates(None, None, Some(config.path()), Some(exe.path()));
        let name = rwf_cmigemo::LIBRARY_FILE_NAME;
        assert_eq!(defaults[0], exe.path().join(name));
        assert_eq!(defaults[1], config.path().join("rwf").join(name));
    }

    fn engine_label(search: &SearchModel) -> String {
        search.migemo_engine_label().unwrap()
    }

    #[test]
    fn no_library_falls_back_to_the_built_in_engine() {
        let dir = tempfile::tempdir().unwrap();
        let normal = write_normal(dir.path());
        let mut search = SearchModel::new();
        search
            .load_first_migemo(
                &[normal],
                &[dir.path().join(rwf_cmigemo::LIBRARY_FILE_NAME)],
            )
            .unwrap();
        assert_eq!(engine_label(&search), "built-in");
    }

    #[test]
    fn unloadable_library_falls_back_to_the_built_in_engine() {
        let dir = tempfile::tempdir().unwrap();
        let normal = write_normal(dir.path());
        let bogus = dir.path().join(rwf_cmigemo::LIBRARY_FILE_NAME);
        fs::write(&bogus, b"not a shared library").unwrap();
        let mut search = SearchModel::new();
        search.load_first_migemo(&[normal], &[bogus]).unwrap();
        assert_eq!(engine_label(&search), "built-in");
        search.use_migemo = true;
        assert!(search.get_migemo_regex("nihon", true).is_some());
    }

    #[test]
    fn compact_only_falls_back_to_the_built_in_engine() {
        let dir = tempfile::tempdir().unwrap();
        let compact = write_compact(dir.path());
        let bogus = dir.path().join(rwf_cmigemo::LIBRARY_FILE_NAME);
        fs::write(&bogus, b"not a shared library").unwrap();
        assert!(file_is_compact_dict(&compact));
        let mut search = SearchModel::new();
        search
            .load_first_migemo(std::slice::from_ref(&compact), &[bogus])
            .unwrap();
        assert_eq!(engine_label(&search), "built-in");
        assert_eq!(search.migemo_dict_path(), Some(&*compact.to_string_lossy()));
    }

    #[test]
    fn loading_a_dictionary_directly_writes_no_disk_cache() {
        // Only the start-up loader may write to the user's cache folder.
        let dir = tempfile::tempdir().unwrap();
        let normal = write_normal(dir.path());
        let mut search = SearchModel::new();
        search.load_migemo_dict(&normal).unwrap();
        assert!(search.migemo_disk_cache.is_none());
    }

    /// A real C/Migemo, when one is available: `RWF_MIGEMO_LIBRARY` and
    /// `RWF_MIGEMO_DICT`, else Debian's `cmigemo` package. Skipped without one,
    /// unless `RWF_REQUIRE_MIGEMO=1` (Linux CI).
    fn real_library() -> Option<(PathBuf, PathBuf)> {
        let lib = std::env::var_os("RWF_MIGEMO_LIBRARY")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/lib/x86_64-linux-gnu/libmigemo.so.1"));
        let dict = std::env::var_os("RWF_MIGEMO_DICT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/share/cmigemo/utf-8/migemo-dict"));
        if lib.is_file() && dict.is_file() {
            return Some((lib, dict));
        }
        assert!(
            std::env::var("RWF_REQUIRE_MIGEMO").as_deref() != Ok("1"),
            "RWF_REQUIRE_MIGEMO=1 but no C/Migemo at {lib:?} / {dict:?}"
        );
        None
    }

    #[test]
    fn real_library_is_preferred_and_guards_unescaped_queries() {
        let Some((lib, dict)) = real_library() else {
            return;
        };
        let mut search = SearchModel::new();
        search.load_first_migemo(&[dict], &[lib]).unwrap();
        assert!(engine_label(&search).starts_with("C/Migemo "));
        search.use_migemo = true;

        let pattern = search.get_migemo_regex("nihon", false).unwrap();
        let re = Regex::new(&pattern).unwrap();
        assert!(re.is_match("日本.txt") && re.is_match("NIHON"), "{pattern}");
        assert!(!pattern.contains(r"\s*"), "{pattern}");
        let escapes = match &search.migemo_engine {
            Some(MigemoEngine::Library(m)) => m.lock().unwrap().escapes_metacharacters(),
            _ => unreachable!(),
        };
        for (q, hit, miss) in [
            ("c++", "c++.txt", "cc.txt"),
            ("(a|b)", "(a|b).log", "a.log"),
            ("[x]", "[x].md", "x.md"),
            ("a*", "a*.rs", "aaa.rs"),
        ] {
            let got = search.get_migemo_regex(q, false);
            if escapes {
                // 1.8.0+: metacharacters come back escaped, so they match literally.
                let p = got.unwrap_or_else(|| panic!("{q}: no pattern"));
                let re = Regex::new(&p).unwrap();
                assert!(re.is_match(hit) && !re.is_match(miss), "{q} => {p}");
            } else {
                // Older C/Migemo leaves them bare (`c++` gives `++`): plain text.
                assert_eq!(got, None, "{q}");
            }
        }
        // `.` and `-` are escaped / literal and still go through C/Migemo.
        assert!(search.get_migemo_regex("file.txt", false).is_some());
        assert!(search.get_migemo_regex("ka-do", false).is_some());
    }

    /// C/Migemo 1.8.0+ writes `\c` for every `c` in ESCAPE_CHARS, both in plain
    /// sequences and inside `[...]` classes; each form must compile in Rust's
    /// regex and match `c` literally. Runs without any library.
    #[test]
    fn escape_chars_are_valid_escapes_in_rust_regex() {
        for c in rwf_cmigemo::ESCAPE_CHARS.chars() {
            let text = format!("x{c}y");
            for pattern in [format!(r"x\{c}y"), format!(r"x[a\{c}]y")] {
                let re = Regex::new(&pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"));
                assert!(re.is_match(&text), "{pattern} vs {text}");
                assert!(!re.is_match("x\ny") && !re.is_match("xzy"), "{pattern}");
            }
        }
        // `-` escaped inside a class is a literal, never a range.
        let re = Regex::new(r"^[a\-c]$").unwrap();
        assert!(re.is_match("-") && !re.is_match("b"));
    }

    #[test]
    fn converted_text_dict_is_cached_on_disk() {
        let dict_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let path = write_normal(dict_dir.path());
        let data = fs::read(&path).unwrap();

        let first = compact_from_text(&path, &data, Some(cache_dir.path())).unwrap();
        assert!(disk_cache_file(cache_dir.path(), &path).is_file());

        // Reading the file directly bypasses the in-process cache.
        let stamp = {
            let m = fs::metadata(&path).unwrap();
            (m.modified().unwrap(), m.len())
        };
        let from_disk = read_disk_cache(cache_dir.path(), &path, stamp).unwrap();
        assert_eq!(from_disk, *first);

        // A changed source length invalidates the entry.
        let again = read_disk_cache(cache_dir.path(), &path, (stamp.0, stamp.1 + 1));
        assert!(again.is_none(), "length change must invalidate");
    }

    #[test]
    fn damaged_disk_cache_is_a_miss() {
        let dict_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let path = write_normal(dict_dir.path());
        let data = fs::read(&path).unwrap();
        let stamp = {
            let m = fs::metadata(&path).unwrap();
            (m.modified().unwrap(), m.len())
        };
        compact_from_text(&path, &data, Some(cache_dir.path())).unwrap();
        let file = disk_cache_file(cache_dir.path(), &path);
        let mut bytes = fs::read(&file).unwrap();
        bytes.truncate(bytes.len() - 3);
        fs::write(&file, bytes).unwrap();
        assert!(read_disk_cache(cache_dir.path(), &path, stamp).is_none());
        fs::write(&file, b"junk").unwrap();
        assert!(read_disk_cache(cache_dir.path(), &path, stamp).is_none());
    }
}
