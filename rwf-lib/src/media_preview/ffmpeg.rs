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

/// Extract the preview frame. Videos seek to 3 s and retry at 0 s when that yields
/// nothing — ffmpeg exits 0 with **empty output** when the seek is past the end.
pub fn extract_frame(
    program: &OsStr,
    path: &Path,
    kind: MediaKind,
    is_cancelled: &dyn Fn() -> bool,
) -> PreviewResult {
    let seeks: &[Option<&str>] = match kind {
        MediaKind::Video => &[Some("3"), Some("0")],
        MediaKind::Image => &[None],
    };
    let mut last = PreviewFailure::rejected("ffmpeg produced no frame");
    for seek in seeks {
        match run_once(program, path, *seek, is_cancelled) {
            Ok(stdout) if stdout.is_empty() => continue,
            Ok(stdout) => return ppm::parse_p6(&stdout).map_err(PreviewFailure::rejected),
            Err(f) if f.kind == FailureKind::Unavailable => return Err(f),
            Err(f) => last = f,
        }
    }
    Err(last)
}

fn run_once(
    program: &OsStr,
    path: &Path,
    seek: Option<&str>,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, PreviewFailure> {
    let mut cmd = Command::new(program);
    cmd.args(["-v", "error", "-nostdin"]);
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
        let first = String::from_utf8_lossy(&err)
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim().to_string())
            .unwrap_or_else(|| format!("ffmpeg exited with {status}"));
        return Err(PreviewFailure::rejected(first));
    }
    Ok(out)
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

    #[test]
    fn a_missing_program_is_unavailable_not_rejected() {
        let f = extract_frame(
            OsStr::new("rwf-test-no-such-ffmpeg-7d1c"),
            Path::new("x.png"),
            MediaKind::Image,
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
