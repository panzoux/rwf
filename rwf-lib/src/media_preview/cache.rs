//! On-disk preview cache (`plan/7.24.media_preview.md` §3.4).
//!
//! `<key>.img`  = MAGIC | version u8 | width u32 LE | height u32 LE | zlib(rgb)
//! `<key>.miss` = UTF-8 failure detail of a `FileRejected` preview
//! Writes go to a temp file and are renamed into place. A hit refreshes the file's
//! mtime so the size sweep evicts least-recently-used entries first.

use super::CanonicalImage;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAGIC: &[u8; 4] = b"RWFP";
/// Bump when the stored format or the canonical size (`MAX_SIDE`) changes.
// v2 (2026-11-28) added the source size; the version is part of the file name, so v1
// files are simply never looked up again and age out through `sweep`.
const FORMAT_VERSION: u8 = 2;
const HEADER_LEN: usize = 4 + 1 + 4 + 4 + 4 + 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    name: String,
}

impl CacheKey {
    pub fn new(path: &Path, meta: &fs::Metadata) -> Self {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        Self::from_parts(&path.to_string_lossy(), mtime, meta.len())
    }

    pub fn from_parts(path: &str, mtime_nanos: u128, size: u64) -> Self {
        let hash = fnv1a_128(path.as_bytes());
        Self {
            name: format!("{hash:032x}-{mtime_nanos:x}-{size:x}-v{FORMAT_VERSION}"),
        }
    }

    fn image_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.img", self.name))
    }

    fn miss_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.miss", self.name))
    }
}

/// FNV-1a, 128-bit. Not cryptographic; mtime and size in the key make collisions moot.
fn fnv1a_128(bytes: &[u8]) -> u128 {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    bytes
        .iter()
        .fold(OFFSET, |h, &b| (h ^ u128::from(b)).wrapping_mul(PRIME))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Hit(CanonicalImage),
    /// A cached `FileRejected` failure, with its detail.
    Miss(String),
    Absent,
}

pub fn read(dir: &Path, key: &CacheKey) -> Lookup {
    let img_path = key.image_path(dir);
    if let Ok(bytes) = fs::read(&img_path) {
        if let Some(img) = decode(&bytes) {
            let _ = filetime::set_file_mtime(&img_path, filetime::FileTime::now());
            return Lookup::Hit(img);
        }
    }
    match fs::read_to_string(key.miss_path(dir)) {
        Ok(detail) => Lookup::Miss(detail),
        Err(_) => Lookup::Absent,
    }
}

pub fn write_image(dir: &Path, key: &CacheKey, img: &CanonicalImage) -> std::io::Result<()> {
    write_atomic(dir, &key.image_path(dir), &encode(img)?)
}

pub fn write_miss(dir: &Path, key: &CacheKey, detail: &str) -> std::io::Result<()> {
    write_atomic(dir, &key.miss_path(dir), detail.as_bytes())
}

fn encode(img: &CanonicalImage) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(HEADER_LEN + img.rgb.len() / 4);
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    out.extend_from_slice(&img.width.to_le_bytes());
    out.extend_from_slice(&img.height.to_le_bytes());
    out.extend_from_slice(&img.source_width.to_le_bytes());
    out.extend_from_slice(&img.source_height.to_le_bytes());
    let mut z = flate2::write::ZlibEncoder::new(out, flate2::Compression::fast());
    z.write_all(&img.rgb)?;
    z.finish()
}

fn decode(bytes: &[u8]) -> Option<CanonicalImage> {
    let header = bytes.get(..HEADER_LEN)?;
    if &header[..4] != MAGIC || header[4] != FORMAT_VERSION {
        return None;
    }
    let width = u32::from_le_bytes(header[5..9].try_into().ok()?);
    let height = u32::from_le_bytes(header[9..13].try_into().ok()?);
    let source_width = u32::from_le_bytes(header[13..17].try_into().ok()?);
    let source_height = u32::from_le_bytes(header[17..21].try_into().ok()?);
    let mut rgb = Vec::new();
    // Bound decompression so a corrupt or hostile cache file cannot inflate
    // past the largest image `CanonicalImage::new` would accept anyway.
    let limit = u64::from(super::MAX_SIDE) * u64::from(super::MAX_SIDE) * 3 + 1;
    flate2::read::ZlibDecoder::new(&bytes[HEADER_LEN..])
        .take(limit)
        .read_to_end(&mut rgb)
        .ok()?;
    CanonicalImage::new(width, height, rgb)
        .map(|img| img.with_source_size(source_width, source_height))
}

fn write_atomic(dir: &Path, final_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = final_path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, final_path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[derive(Debug, Clone, Copy)]
pub struct SweepLimits {
    pub max_age: Duration,
    pub max_total_bytes: u64,
}

impl Default for SweepLimits {
    fn default() -> Self {
        Self {
            max_age: Duration::from_secs(30 * 86_400),
            max_total_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub removed: usize,
    pub kept_bytes: u64,
}

/// Delete entries older than `max_age`, then the least recently used until the total
/// is at most `max_total_bytes`. A missing directory is an empty cache.
pub fn sweep(dir: &Path, limits: SweepLimits, now: SystemTime) -> std::io::Result<SweepReport> {
    let listing = match fs::read_dir(dir) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SweepReport::default()),
        Err(e) => return Err(e),
    };
    let mut entries: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    for entry in listing {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_file() {
            entries.push((
                entry.path(),
                meta.modified().unwrap_or(UNIX_EPOCH),
                meta.len(),
            ));
        }
    }

    let mut removed = 0;
    entries.retain(|(path, mtime, _)| {
        let expired = now
            .duration_since(*mtime)
            .is_ok_and(|age| age > limits.max_age);
        if expired && fs::remove_file(path).is_ok() {
            removed += 1;
            return false;
        }
        true
    });

    entries.sort_by_key(|(_, mtime, _)| *mtime); // oldest first
    let mut total: u64 = entries.iter().map(|(_, _, len)| len).sum();
    for (path, _, len) in &entries {
        if total <= limits.max_total_bytes {
            break;
        }
        if fs::remove_file(path).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    Ok(SweepReport {
        removed,
        kept_bytes: total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img() -> CanonicalImage {
        CanonicalImage::new(2, 2, (0u8..12).collect()).unwrap()
    }

    #[test]
    fn key_changes_with_path_mtime_and_size() {
        let a = CacheKey::from_parts("C:\\a.png", 1, 10);
        assert_eq!(a, CacheKey::from_parts("C:\\a.png", 1, 10));
        assert_ne!(a, CacheKey::from_parts("C:\\b.png", 1, 10));
        assert_ne!(a, CacheKey::from_parts("C:\\a.png", 2, 10));
        assert_ne!(a, CacheKey::from_parts("C:\\a.png", 1, 11));
    }

    #[test]
    fn key_from_metadata_tracks_the_file_contents() {
        let dir = crate::test_utils::temp_dir();
        let p = dir.path().join("a.png");
        fs::write(&p, b"abc").unwrap();
        let k1 = CacheKey::new(&p, &fs::metadata(&p).unwrap());
        assert_eq!(k1, CacheKey::new(&p, &fs::metadata(&p).unwrap()));
        fs::write(&p, b"abcd").unwrap();
        assert_ne!(k1, CacheKey::new(&p, &fs::metadata(&p).unwrap()));
    }

    #[test]
    fn fnv1a_128_matches_the_reference_vector() {
        // FNV-1a 128 of "a" (reference value from the FNV spec test suite).
        assert_eq!(fnv1a_128(b"a"), 0xd228_cb69_6f1a_8caf_7891_2b70_4e4a_8964);
    }

    #[test]
    fn image_round_trips_through_the_cache() {
        let dir = crate::test_utils::temp_dir();
        let cache = dir.path().join("thumbs");
        let key = CacheKey::from_parts("x", 1, 1);
        assert_eq!(read(&cache, &key), Lookup::Absent);
        write_image(&cache, &key, &img()).unwrap();
        assert_eq!(read(&cache, &key), Lookup::Hit(img()));
    }

    #[test]
    fn the_source_size_survives_the_cache() {
        let dir = crate::test_utils::temp_dir();
        let key = CacheKey::from_parts("big", 1, 1);
        let big = img().with_source_size(4000, 3000);
        write_image(dir.path(), &key, &big).unwrap();
        match read(dir.path(), &key) {
            Lookup::Hit(got) => {
                assert_eq!((got.width, got.height), (2, 2));
                assert_eq!((got.source_width, got.source_height), (4000, 3000));
            }
            other => panic!("expected a hit, got {other:?}"),
        }
    }

    #[test]
    fn miss_round_trips_and_a_corrupt_image_reads_as_absent() {
        let dir = crate::test_utils::temp_dir();
        let key = CacheKey::from_parts("x", 1, 1);
        write_miss(dir.path(), &key, "bad file").unwrap();
        assert_eq!(read(dir.path(), &key), Lookup::Miss("bad file".into()));

        let key2 = CacheKey::from_parts("y", 1, 1);
        fs::write(key2.image_path(dir.path()), b"RWFP\x01garbage").unwrap();
        assert_eq!(read(dir.path(), &key2), Lookup::Absent);
    }

    #[test]
    fn a_wrong_format_version_is_not_a_hit() {
        let mut bytes = encode(&img()).unwrap();
        bytes[4] = FORMAT_VERSION + 1;
        assert!(decode(&bytes).is_none());
    }

    fn file_with_age(dir: &Path, name: &str, len: usize, age: Duration, now: SystemTime) {
        let p = dir.join(name);
        fs::write(&p, vec![0u8; len]).unwrap();
        let t = now.checked_sub(age).unwrap();
        filetime::set_file_mtime(&p, filetime::FileTime::from_system_time(t)).unwrap();
    }

    #[test]
    fn sweep_removes_entries_older_than_max_age() {
        let dir = crate::test_utils::temp_dir();
        let now = SystemTime::now();
        file_with_age(
            dir.path(),
            "old.img",
            10,
            Duration::from_secs(40 * 86_400),
            now,
        );
        file_with_age(dir.path(), "new.img", 10, Duration::from_secs(60), now);
        let r = sweep(dir.path(), SweepLimits::default(), now).unwrap();
        assert_eq!(r.removed, 1);
        assert!(!dir.path().join("old.img").exists());
        assert!(dir.path().join("new.img").exists());
    }

    #[test]
    fn sweep_evicts_least_recently_used_until_under_the_size_cap() {
        let dir = crate::test_utils::temp_dir();
        let now = SystemTime::now();
        file_with_age(dir.path(), "a.img", 100, Duration::from_secs(300), now);
        file_with_age(dir.path(), "b.img", 100, Duration::from_secs(200), now);
        file_with_age(dir.path(), "c.img", 100, Duration::from_secs(100), now);
        let limits = SweepLimits {
            max_age: Duration::from_secs(86_400),
            max_total_bytes: 150,
        };
        let r = sweep(dir.path(), limits, now).unwrap();
        assert_eq!((r.removed, r.kept_bytes), (2, 100));
        assert!(dir.path().join("c.img").exists(), "newest survives");
    }

    #[test]
    fn sweep_of_a_missing_dir_is_a_no_op() {
        let dir = crate::test_utils::temp_dir();
        let r = sweep(
            &dir.path().join("nope"),
            SweepLimits::default(),
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(r, SweepReport::default());
    }
}
