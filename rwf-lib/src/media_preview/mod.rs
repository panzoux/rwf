//! Image / video preview for the viewer (Phase 7.24, design: `plan/7.24.media_preview.md` §3).
//!
//! `ffmpeg` decodes the first frame and shrinks it (long side ≤ [`MAX_SIDE`]) to a PPM on
//! stdout; the RGB is cached on disk. Everything here **blocks** and must only run inside
//! a job — never from a transition handler or the draw path.
//!
//! Leaf module: it must not depend on any other rwf-lib module (`model::viewer` depends
//! on it; keep the module graph acyclic).

// Wired up by `load_preview` (ffmpeg task); `expect` turns into a warning once it is used.
#[cfg_attr(not(test), expect(dead_code, reason = "used once load_preview lands"))]
mod cache;
#[cfg_attr(not(test), expect(dead_code, reason = "used once load_preview lands"))]
mod ppm;

pub use cache::{sweep, SweepLimits, SweepReport};

use std::path::Path;
use std::sync::Arc;

/// Longest side, in pixels, of the image ffmpeg produces and the cache stores.
pub const MAX_SIDE: u32 = 640;

/// Program name spawned for decoding (resolved through `PATH`).
pub const FFMPEG_PROGRAM: &str = "ffmpeg";

/// A decoded frame at its canonical (cached) size: `rgb` is `width * height * 3` bytes,
/// row-major, 8-bit RGB.
#[derive(Clone, PartialEq, Eq)]
pub struct CanonicalImage {
    pub width: u32,
    pub height: u32,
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
            rgb: rgb.into(),
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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
