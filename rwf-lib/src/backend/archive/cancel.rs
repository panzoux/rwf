//! Stopping an archive operation in the middle of a file, without leaving the
//! half-written output behind.

use std::io::{Error, Read, Result, Seek, SeekFrom, Write};
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// A stream that fails once `token` is cancelled, which stops whatever is copying it.
pub(super) struct Cancellable<T> {
    inner: T,
    token: CancellationToken,
}

impl<T> Cancellable<T> {
    pub(super) fn new(inner: T, token: &CancellationToken) -> Self {
        Self {
            inner,
            token: token.clone(),
        }
    }

    fn check(&self) -> Result<()> {
        if self.token.is_cancelled() {
            // Not `Interrupted`: `io::copy` retries that one.
            return Err(Error::other("Operation cancelled"));
        }
        Ok(())
    }
}

impl<T: Read> Read for Cancellable<T> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.check()?;
        self.inner.read(buf)
    }
}

impl<T: Write> Write for Cancellable<T> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.check()?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
}

impl<T: Seek> Seek for Cancellable<T> {
    fn seek(&mut self, pos: SeekFrom) -> Result<u64> {
        self.inner.seek(pos)
    }
}

/// Write `data` to a new file at `dest`. If that fails or is cancelled, the file is
/// removed: cut short, it would look like any other extracted file.
pub(super) fn extract_file_to(
    data: &mut dyn Read,
    dest: &Path,
    token: &CancellationToken,
) -> Result<()> {
    let mut out = std::fs::File::create(dest)?;
    let copied = std::io::copy(&mut Cancellable::new(data, token), &mut out);
    drop(out);
    if copied.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    copied.map(|_| ())
}

/// Create the archive `dest` with `fill`, removing it if that fails or is cancelled.
pub(super) fn create_archive_file(
    dest: &Path,
    fill: impl FnOnce(std::fs::File) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let filled = fill(std::fs::File::create(dest)?);
    if filled.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    filled
}

#[cfg(test)]
mod tests {
    use super::super::{
        ArchiveHandler, MultiFormatArchiveHandler, SevenZArchiveHandler, TarArchiveHandler,
        ZipArchiveHandler,
    };
    use crate::model::Location;
    use std::path::{Path, PathBuf};
    use tokio_util::sync::CancellationToken;

    /// Handlers with the MiB they take long enough over to be cancelled half-way.
    fn handlers() -> Vec<(&'static str, usize, Box<dyn ArchiveHandler>)> {
        vec![
            ("a.zip", 8, Box::new(ZipArchiveHandler::new())),
            ("a.7z", 1, Box::new(SevenZArchiveHandler::new())),
            ("a.tar", 32, Box::new(TarArchiveHandler::new())),
            ("a.tgz", 8, Box::new(TarArchiveHandler::new())),
            // Extracts with 7-Zip's library where there is one.
            ("b.zip", 8, Box::new(MultiFormatArchiveHandler::new())),
        ]
    }

    /// A token cancelled as soon as `path` is there, i.e. while it is being written.
    fn cancelled_once_written(path: PathBuf) -> CancellationToken {
        let token = CancellationToken::new();
        let canceller = token.clone();
        std::thread::spawn(move || {
            // Not sleeping: on Windows that can take longer than writing the file.
            let start = std::time::Instant::now();
            while !path.exists() && start.elapsed().as_secs() < 30 {
                std::thread::yield_now();
            }
            canceller.cancel();
        });
        token
    }

    /// The folder `src` holding one file of `mib` MiB.
    fn big_source(dir: &Path, mib: usize) -> PathBuf {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let mut x = 1u32;
        let data: Vec<u8> = (0..mib << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                // Hard to compress in parts, so that creating takes a while too.
                (x & 0x3f) as u8
            })
            .collect();
        std::fs::write(src.join("big.bin"), data).unwrap();
        src
    }

    #[tokio::test]
    async fn cancelling_stops_inside_a_file_and_leaves_no_part_of_it() {
        let dir = tempfile::tempdir().unwrap();
        for (name, mib, handler) in handlers() {
            let src = big_source(dir.path(), mib);
            let archive = dir.path().join(name);
            let location = Location::Local(archive.clone());
            let sources = [Location::Local(src.clone())];

            let token = cancelled_once_written(archive.clone());
            let created = handler.create_archive(&sources, &location, &token).await;
            assert!(created.is_err(), "{name}: creating went on");
            assert!(!archive.exists(), "{name}: part of the archive is left");

            handler
                .create_archive(&sources, &location, &CancellationToken::new())
                .await
                .unwrap();

            let inner = Location::Archive {
                archive_path: Box::new(location.clone()),
                inner_path: PathBuf::from("src"),
            };
            for (what, from, file) in [
                ("all", &location, "src/big.bin"),
                ("sub", &inner, "big.bin"),
            ] {
                let out = dir.path().join(format!("{name}-{what}"));
                std::fs::create_dir(&out).unwrap();
                let dest = Location::Local(out.clone());

                let token = cancelled_once_written(out.join(file));
                let extracted = handler.extract_all(from, &dest, &token).await;
                assert!(extracted.is_err(), "{name} {what}: extracting went on");
                assert!(!out.join(file).exists(), "{name} {what}: part is left");

                handler
                    .extract_all(from, &dest, &CancellationToken::new())
                    .await
                    .unwrap();
                assert_eq!(
                    std::fs::read(out.join(file)).unwrap(),
                    std::fs::read(src.join("big.bin")).unwrap(),
                    "{name} {what}"
                );
            }
        }
    }
}
