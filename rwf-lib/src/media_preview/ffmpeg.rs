//! Run ffmpeg to extract one shrunken frame as PPM on stdout (§3.3).
//!
//! Spawned directly (no shell), stdin null, stdout/stderr piped — rwf's own stdout is
//! reserved (docs/IMPLICIT_CONTRACTS.md §1). Both pipes are drained on threads so a
//! large frame cannot deadlock the child.

use super::{ppm, FailureKind, MediaKind, PreviewFailure, PreviewResult, MAX_SIDE};
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(25);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn scale_filter() -> String {
    // Shrink only: a 16 px icon stays 16 px (verified with ffmpeg 8.1, 2026-11-28).
    format!(
        "scale='min({m},iw)':'min({m},ih)':force_original_aspect_ratio=decrease",
        m = MAX_SIDE
    )
}

/// Extract the preview frame. With `hw_accel` set, a video is first decoded with
/// `-hwaccel <hw_accel>`; if that yields no frame (unsupported method, driver error)
/// it is decoded again on the CPU, so a bad setting costs time but never the preview.
pub fn extract_frame(
    program: &OsStr,
    path: &Path,
    kind: MediaKind,
    hw_accel: Option<&str>,
    is_cancelled: &dyn Fn() -> bool,
) -> PreviewResult {
    if let (MediaKind::Video, Some(method)) = (kind, hw_accel) {
        match extract_with(program, path, kind, Some(method), is_cancelled) {
            Ok(img) => return Ok(img),
            Err(f) if f.kind == FailureKind::Unavailable => return Err(f),
            Err(f) => tracing::debug!("-hwaccel {method} failed ({}), retrying on CPU", f.detail),
        }
    }
    extract_with(program, path, kind, None, is_cancelled)
}

/// Videos seek to 3 s and retry at 0 s when that yields nothing — ffmpeg exits 0 with
/// **empty output** when the seek is past the end, and also when the keyframe-only
/// seek finds no keyframe after 3 s.
fn extract_with(
    program: &OsStr,
    path: &Path,
    kind: MediaKind,
    hw_accel: Option<&str>,
    is_cancelled: &dyn Fn() -> bool,
) -> PreviewResult {
    let seeks: &[Option<&str>] = match kind {
        MediaKind::Video => &[Some("3"), Some("0")],
        MediaKind::Image => &[None],
    };
    let mut last = PreviewFailure::rejected("ffmpeg produced no frame");
    for seek in seeks {
        match run_once(program, path, kind, hw_accel, *seek, is_cancelled) {
            Ok((stdout, _)) if stdout.is_empty() => continue,
            Ok((stdout, stderr)) => {
                let img = ppm::parse_p6(&stdout).map_err(PreviewFailure::rejected)?;
                let (w, h) = source_size(&String::from_utf8_lossy(&stderr))
                    .map(|(w, h)| oriented_like(w, h, img.width, img.height))
                    .unwrap_or((0, 0));
                return Ok(img.with_source_size(w, h));
            }
            Err(f) if f.kind == FailureKind::Unavailable => return Err(f),
            Err(f) => last = f,
        }
    }
    Err(last)
}

/// The input stream's size from ffmpeg's `level+info` log: the first `Video:` line
/// of the `Input #0` section, e.g. `Stream #0:0: Video: png, rgb24(pc), 1500x1000 [SAR 1:1]`.
/// Fields are split on `", "` and only a field's first word is tried, so codec tags
/// such as `(avc1 / 0x31637661)` are never mistaken for a size.
fn source_size(stderr: &str) -> Option<(u32, u32)> {
    let input = stderr.split("Output #0").next()?;
    let line = input.lines().find(|l| l.contains(" Video: "))?;
    line.split(", ").find_map(|field| {
        let (w, h) = field.split_whitespace().next()?.split_once('x')?;
        let parse = |s: &str| {
            (!s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u32>().ok())
                .flatten()
        };
        Some((parse(w)?, parse(h)?))
    })
}

/// ffmpeg auto-rotates by the display matrix, but logs the stored (unrotated) size.
/// Swap it when the decoded frame's orientation says the picture was turned.
fn oriented_like(src_w: u32, src_h: u32, frame_w: u32, frame_h: u32) -> (u32, u32) {
    if (src_w > src_h) != (frame_w > frame_h) && frame_w != frame_h && src_w != src_h {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    }
}

/// The first `[error]` / `[fatal]` line without its `[context] [level] ` prefix.
fn error_reason(stderr: &str) -> Option<String> {
    stderr.lines().find_map(|l| {
        let at = l
            .find("[error] ")
            .map(|i| i + 8)
            .or_else(|| l.find("[fatal] ").map(|i| i + 8))?;
        let reason = l[at..].trim();
        (!reason.is_empty()).then(|| reason.to_string())
    })
}

/// One ffmpeg run: `Ok((stdout, stderr))` on exit 0.
fn run_once(
    program: &OsStr,
    path: &Path,
    kind: MediaKind,
    hw_accel: Option<&str>,
    seek: Option<&str>,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<u8>, Vec<u8>), PreviewFailure> {
    let mut cmd = Command::new(program);
    // `level+info` tags every line with its level: `info` lines carry the source size,
    // `error` lines the failure reason.
    cmd.args(["-hide_banner", "-loglevel", "level+info", "-nostdin"]);
    if kind == MediaKind::Video {
        // Decode only the keyframe at or after the seek point instead of every frame
        // from the previous keyframe up to 3 s: 2-6x faster (1080p H.264 430 -> 200 ms,
        // 4K HEVC 1500 -> 240 ms; ffmpeg 8.1, 2026-11-28). Hardware decoding was measured
        // too and lost: d3d11va/dxva2 init costs more than one frame's decode.
        cmd.args(["-skip_frame", "nokey", "-noaccurate_seek"]);
    }
    if let Some(method) = hw_accel {
        // One argument, no shell: the configured value cannot inject other options.
        cmd.arg("-hwaccel").arg(method);
    }
    if let Some(s) = seek {
        cmd.args(["-ss", s]);
    }
    cmd.arg("-i")
        .arg(path)
        .args(["-frames:v", "1", "-vf"])
        .arg(scale_filter())
        .args(["-c:v", "ppm", "-f", "image2pipe", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(PreviewFailure::unavailable("ffmpeg not found on PATH"))
        }
        Err(e) => {
            return Err(PreviewFailure::unavailable(format!(
                "cannot start ffmpeg: {e}"
            )))
        }
    };
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);

    let started = Instant::now();
    let status = loop {
        if is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PreviewFailure::unavailable("cancelled"));
        }
        if started.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PreviewFailure::unavailable(format!(
                "ffmpeg timed out after {}s",
                TIMEOUT.as_secs()
            )));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PreviewFailure::unavailable(format!(
                    "waiting for ffmpeg failed: {e}"
                )));
            }
        }
    };
    let out = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    if !status.success() {
        let reason = error_reason(&String::from_utf8_lossy(&err))
            .unwrap_or_else(|| format!("ffmpeg exited with {status}"));
        return Err(PreviewFailure::rejected(reason));
    }
    Ok((out, err))
}

fn drain<R: Read + Send + 'static>(mut pipe: R) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lines as ffmpeg 8.1 prints them with `-hide_banner -loglevel level+info`.
    const PNG_LOG: &str = "[info] Input #0, png_pipe, from 'big.png':
        [info]   Duration: N/A, bitrate: N/A
        [info]   Stream #0:0: Video: png, rgb24(pc, gbr/unknown/unknown), 1500x1000 [SAR 1:1 DAR 3:2], 25 fps, 25 tbr, 25 tbn
        [info] Stream mapping:
        [info] Output #0, image2pipe, to 'pipe:':
        [info]   Stream #0:0: Video: ppm, rgb24(pc, gbr/unknown/unknown, progressive), 640x427 [SAR 1281:1280 DAR 3:2], q=2-31
";
    const MP4_LOG: &str = "[info] Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'v.mp4':
        [info]   Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 1920x1080 [SAR 1:1 DAR 16:9], 5377 kb/s, 30 fps
        [info] Output #0, image2pipe, to 'pipe:':
        [info]   Stream #0:0(und): Video: ppm, rgb24(pc, gbr/unknown/unknown, progressive), 640x360 [SAR 1:1 DAR 16:9]
";
    const BAD_LOG: &str =
        "[png @ 000001772bae7a40] [error] Invalid PNG signature 0x6E6F74206120706E.
        [in#0/image2 @ 000001772bae63c0] [warning] Could not find codec parameters
        [vf#0:0 @ 000001772baeaec0] [error] Cannot determine format of input 0:0 after EOF
        [info] Conversion failed!
";

    #[test]
    fn source_size_reads_the_input_stream_not_the_output() {
        assert_eq!(source_size(PNG_LOG), Some((1500, 1000)));
        // The codec tag `0x31637661` must not be read as a size.
        assert_eq!(source_size(MP4_LOG), Some((1920, 1080)));
        assert_eq!(source_size(BAD_LOG), None);
        assert_eq!(source_size(""), None);
    }

    #[test]
    fn a_rotated_frame_swaps_the_logged_size() {
        // Portrait phone video: stored 1920x1080, displayed 360x640.
        assert_eq!(oriented_like(1920, 1080, 360, 640), (1080, 1920));
        assert_eq!(oriented_like(1920, 1080, 640, 360), (1920, 1080));
        assert_eq!(oriented_like(500, 500, 300, 400), (500, 500));
    }

    #[test]
    fn error_reason_is_the_first_error_line_without_its_prefix() {
        assert_eq!(
            error_reason(BAD_LOG).as_deref(),
            Some("Invalid PNG signature 0x6E6F74206120706E.")
        );
        assert_eq!(error_reason(PNG_LOG), None);
    }

    #[test]
    fn a_missing_program_is_unavailable_not_rejected() {
        let f = extract_frame(
            OsStr::new("rwf-test-no-such-ffmpeg-7d1c"),
            Path::new("x.png"),
            MediaKind::Image,
            None,
            &|| false,
        )
        .unwrap_err();
        assert_eq!(f.kind, FailureKind::Unavailable);
        assert!(f.detail.contains("not found"), "{}", f.detail);
    }

    #[test]
    fn scale_filter_only_shrinks_to_max_side() {
        assert_eq!(
            scale_filter(),
            "scale='min(640,iw)':'min(640,ih)':force_original_aspect_ratio=decrease"
        );
    }
}
