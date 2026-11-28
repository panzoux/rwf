//! Image / video preview for the viewer (Phase 7.24, design: `plan/7.24.media_preview.md` §3).
//!
//! `ffmpeg` decodes the first frame and shrinks it (long side ≤ [`MAX_SIDE`]) to a PPM on
//! stdout; the RGB is cached on disk. Everything here **blocks** and must only run inside
//! a job — never from a transition handler or the draw path.
//!
//! Leaf module: it must not depend on any other rwf-lib module (`model::viewer` depends
//! on it; keep the module graph acyclic).

mod cache;
mod ffmpeg;
mod ppm;

pub use cache::{sweep, SweepLimits, SweepReport};

use std::path::Path;
use std::sync::Arc;

/// Longest side, in pixels, of the image ffmpeg produces and the cache stores.
pub const MAX_SIDE: u32 = 640;

/// Program name spawned for decoding (resolved through `PATH`).
pub const FFMPEG_PROGRAM: &str = "ffmpeg";

/// A decoded frame at its canonical (cached) size: `rgb` is `width * height * 3` bytes,
/// row-major, 8-bit RGB. `source_width` × `source_height` is the file's own size, which
/// the canonical frame may have been shrunk from; it is what the viewer title reports.
#[derive(Clone, PartialEq, Eq)]
pub struct CanonicalImage {
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub rgb: Arc<[u8]>,
}

impl CanonicalImage {
    /// `None` when a side is 0 or larger than [`MAX_SIDE`], or `rgb` is not exactly
    /// `width * height * 3` bytes.
    pub fn new(width: u32, height: u32, rgb: Vec<u8>) -> Option<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(3)?;
        if width == 0
            || height == 0
            || width > MAX_SIDE
            || height > MAX_SIDE
            || rgb.len() != expected
        {
            return None;
        }
        Some(Self {
            width,
            height,
            source_width: width,
            source_height: height,
            rgb: rgb.into(),
        })
    }

    /// Record the size of the file the frame came from. A zero side means "unknown"
    /// and keeps the canonical size.
    #[must_use]
    pub fn with_source_size(mut self, width: u32, height: u32) -> Self {
        if width > 0 && height > 0 {
            self.source_width = width;
            self.source_height = height;
        }
        self
    }

    /// Pixel at (`x`, `y`). Callers stay inside `width` × `height`.
    pub fn pixel(&self, x: u32, y: u32) -> (u8, u8, u8) {
        debug_assert!(
            x < self.width && y < self.height,
            "pixel ({x}, {y}) outside {}x{}",
            self.width,
            self.height
        );
        let i = ((y as usize) * (self.width as usize) + x as usize) * 3;
        (self.rgb[i], self.rgb[i + 1], self.rgb[i + 2])
    }
}

impl std::fmt::Debug for CanonicalImage {
    // The pixel buffer is up to 1.2 MB; never dump it into logs or diagnostics.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanonicalImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("source_width", &self.source_width)
            .field("source_height", &self.source_height)
            .finish_non_exhaustive()
    }
}

/// Whose fault a failed preview is — decides whether it may be cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The file itself (corrupt, unsupported). Cached as a `.miss`.
    FileRejected,
    /// The environment (no ffmpeg, timeout, cancelled). Never cached.
    Unavailable,
}

/// A preview that could not be produced, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFailure {
    pub kind: FailureKind,
    /// One line, shown in the viewer title (already trimmed; for ffmpeg errors, the first
    /// non-empty stderr line).
    pub detail: String,
}

impl PreviewFailure {
    pub fn rejected(detail: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::FileRejected,
            detail: detail.into(),
        }
    }

    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Unavailable,
            detail: detail.into(),
        }
    }
}

pub type PreviewResult = Result<CanonicalImage, PreviewFailure>;

/// Which ffmpeg invocation a file needs: videos seek into the stream, images do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

/// Classify by extension (case-insensitive). `None` = not previewable.
pub fn media_kind(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" => {
            Some(MediaKind::Image)
        }
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" => Some(MediaKind::Video),
        _ => None,
    }
}

/// Load the preview of `path`: from `cache_dir` when cached, else via `program`
/// (normally [`FFMPEG_PROGRAM`]) and written back. `cache_dir = None` disables the
/// cache (tests; a machine with no cache dir). Blocks — call from a job only.
pub fn load_preview(
    path: &Path,
    cache_dir: Option<&Path>,
    program: &std::ffi::OsStr,
    hw_accel: Option<&str>,
    is_cancelled: &dyn Fn() -> bool,
) -> PreviewResult {
    let Some(kind) = media_kind(path) else {
        return Err(PreviewFailure::rejected("not an image or video file"));
    };
    let meta = std::fs::metadata(path)
        .map_err(|e| PreviewFailure::rejected(format!("cannot read file: {e}")))?;
    let key = cache::CacheKey::new(path, &meta);
    if let Some(dir) = cache_dir {
        match cache::read(dir, &key) {
            cache::Lookup::Hit(img) => return Ok(img),
            cache::Lookup::Miss(detail) => return Err(PreviewFailure::rejected(detail)),
            cache::Lookup::Absent => {}
        }
    }
    let result = ffmpeg::extract_frame(program, path, kind, hw_accel, is_cancelled);
    if let Some(dir) = cache_dir {
        let stored = match &result {
            Ok(img) => cache::write_image(dir, &key, img),
            Err(f) if f.kind == FailureKind::FileRejected => {
                cache::write_miss(dir, &key, &f.detail)
            }
            Err(_) => Ok(()),
        };
        if let Err(e) = stored {
            tracing::warn!("preview cache write failed: {e}");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_preview::cache::{self, CacheKey, Lookup};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    const NO_FFMPEG: &str = "rwf-test-no-such-ffmpeg-7d1c";

    #[test]
    fn a_cache_hit_needs_no_ffmpeg() {
        let dir = crate::test_utils::temp_dir();
        let file = dir.path().join("pic.png");
        std::fs::write(&file, b"not really a png").unwrap();
        let cache_dir = dir.path().join("thumbs");
        let key = CacheKey::new(&file, &std::fs::metadata(&file).unwrap());
        let img = CanonicalImage::new(1, 1, vec![1, 2, 3]).unwrap();
        cache::write_image(&cache_dir, &key, &img).unwrap();

        let got = load_preview(
            &file,
            Some(&cache_dir),
            OsStr::new(NO_FFMPEG),
            None,
            &|| false,
        );
        assert_eq!(got, Ok(img));
    }

    #[test]
    fn an_unavailable_ffmpeg_is_not_cached() {
        let dir = crate::test_utils::temp_dir();
        let file = dir.path().join("pic.png");
        std::fs::write(&file, b"x").unwrap();
        let cache_dir = dir.path().join("thumbs");
        let got = load_preview(
            &file,
            Some(&cache_dir),
            OsStr::new(NO_FFMPEG),
            None,
            &|| false,
        );
        assert_eq!(got.unwrap_err().kind, FailureKind::Unavailable);
        let key = CacheKey::new(&file, &std::fs::metadata(&file).unwrap());
        assert_eq!(cache::read(&cache_dir, &key), Lookup::Absent);
    }

    #[test]
    fn a_non_media_file_is_rejected_without_running_anything() {
        let got = load_preview(
            Path::new("a.txt"),
            None,
            OsStr::new(NO_FFMPEG),
            None,
            &|| false,
        );
        assert_eq!(got.unwrap_err().kind, FailureKind::FileRejected);
    }

    // ── Real ffmpeg (run manually: `cargo test -p rwf-lib media_preview -- --ignored --test-threads=1`)

    fn make_fixture(dir: &Path, name: &str, lavfi: &str, extra: &[&str]) -> std::path::PathBuf {
        let out = dir.join(name);
        let status = std::process::Command::new(FFMPEG_PROGRAM)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", lavfi])
            .args(extra)
            .arg(&out)
            .status()
            .expect("ffmpeg must be on PATH for --ignored tests");
        assert!(status.success());
        out
    }

    #[test]
    #[ignore = "needs ffmpeg on PATH"]
    fn real_ffmpeg_shrinks_a_video_and_keeps_a_small_image() {
        let dir = crate::test_utils::temp_dir();
        let video = make_fixture(
            dir.path(),
            "v.mp4",
            "testsrc=size=1920x1080:duration=5",
            &["-c:v", "libx264"],
        );
        let small = make_fixture(
            dir.path(),
            "s.png",
            "testsrc=size=16x16",
            &["-frames:v", "1"],
        );
        let short = make_fixture(
            dir.path(),
            "short.mp4",
            "testsrc=size=320x240:duration=1",
            &["-c:v", "libx264"],
        );
        let ff = OsStr::new(FFMPEG_PROGRAM);
        let v = load_preview(&video, None, ff, None, &|| false).unwrap();
        assert_eq!((v.width, v.height), (640, 360));
        assert_eq!((v.source_width, v.source_height), (1920, 1080));
        let s = load_preview(&small, None, ff, None, &|| false).unwrap();
        assert_eq!((s.width, s.height), (16, 16));
        assert_eq!((s.source_width, s.source_height), (16, 16));
        // 1 s clip: the 3 s seek yields nothing, the 0 s retry must succeed.
        let c = load_preview(&short, None, ff, None, &|| false).unwrap();
        assert_eq!((c.width, c.height), (320, 240));
    }

    #[test]
    #[ignore = "needs ffmpeg on PATH"]
    fn real_ffmpeg_falls_back_to_the_cpu_when_the_hwaccel_fails() {
        let dir = crate::test_utils::temp_dir();
        let video = make_fixture(
            dir.path(),
            "v.mp4",
            "testsrc=size=1280x720:duration=5",
            &["-c:v", "libx264"],
        );
        let ff = OsStr::new(FFMPEG_PROGRAM);
        // Not a method ffmpeg knows: the GPU run fails, the CPU retry must answer.
        let bogus = load_preview(&video, None, ff, Some("rwf-no-such-hwaccel"), &|| false)
            .expect("CPU fallback");
        assert_eq!((bogus.source_width, bogus.source_height), (1280, 720));
        // `auto` silently decodes on the CPU when no GPU path is usable.
        let auto = load_preview(&video, None, ff, Some("auto"), &|| false).expect("auto");
        assert_eq!((auto.width, auto.height), (640, 360));
    }

    #[test]
    #[ignore = "needs ffmpeg on PATH"]
    fn real_ffmpeg_rejects_a_corrupt_file_and_caches_the_miss() {
        let dir = crate::test_utils::temp_dir();
        let bad = dir.path().join("bad.png");
        std::fs::write(&bad, b"definitely not a png").unwrap();
        let cache_dir = dir.path().join("thumbs");
        let f = load_preview(
            &bad,
            Some(&cache_dir),
            OsStr::new(FFMPEG_PROGRAM),
            None,
            &|| false,
        )
        .unwrap_err();
        assert_eq!(f.kind, FailureKind::FileRejected);
        // Second call is answered from the .miss without ffmpeg.
        let again = load_preview(&bad, Some(&cache_dir), OsStr::new(NO_FFMPEG), None, &|| {
            false
        });
        assert_eq!(again.unwrap_err().kind, FailureKind::FileRejected);
    }

    #[test]
    fn media_kind_classifies_by_extension_case_insensitively() {
        assert_eq!(media_kind(&PathBuf::from("a.PNG")), Some(MediaKind::Image));
        assert_eq!(media_kind(&PathBuf::from("a.jpeg")), Some(MediaKind::Image));
        assert_eq!(media_kind(&PathBuf::from("a.Mp4")), Some(MediaKind::Video));
        assert_eq!(media_kind(&PathBuf::from("a.mp3")), None);
        assert_eq!(media_kind(&PathBuf::from("a.txt")), None);
        assert_eq!(media_kind(&PathBuf::from("noext")), None);
    }

    #[test]
    fn canonical_image_rejects_a_buffer_of_the_wrong_length() {
        assert!(CanonicalImage::new(2, 2, vec![0; 12]).is_some());
        assert!(CanonicalImage::new(2, 2, vec![0; 11]).is_none());
        assert!(CanonicalImage::new(0, 2, vec![]).is_none());
    }

    #[test]
    fn canonical_image_rejects_a_side_over_max_side() {
        assert!(
            CanonicalImage::new(MAX_SIDE + 1, 1, vec![0; (MAX_SIDE as usize + 1) * 3]).is_none()
        );
        assert!(
            CanonicalImage::new(1, MAX_SIDE + 1, vec![0; (MAX_SIDE as usize + 1) * 3]).is_none()
        );
        assert!(CanonicalImage::new(MAX_SIDE, 1, vec![0; MAX_SIDE as usize * 3]).is_some());
    }

    #[test]
    fn canonical_image_debug_does_not_dump_pixels() {
        let img = CanonicalImage::new(1, 1, vec![1, 2, 3]).unwrap();
        let s = format!("{img:?}");
        assert!(s.contains("width: 1") && !s.contains("rgb"), "{s}");
    }

    #[test]
    fn pixel_reads_row_major_rgb() {
        let img = CanonicalImage::new(2, 2, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]).unwrap();
        assert_eq!(img.pixel(1, 0), (4, 5, 6));
        assert_eq!(img.pixel(0, 1), (7, 8, 9));
        assert_eq!(img.pixel(1, 1), (10, 11, 12));
    }
}
