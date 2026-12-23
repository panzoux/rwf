//! Time limit for directory listings: a drive that stops responding must not hold a
//! worker for ever.

use anyhow::Result;
use std::future::Future;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Why [`bounded`] gave up on a filesystem call.
#[derive(Debug)]
pub(crate) enum Unanswered {
    /// Nothing came back within the limit.
    TimedOut(Duration),
    /// The job was cancelled while waiting.
    Cancelled,
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // "timed out" is what `FailureKind::classify` recognises.
            Self::TimedOut(limit) if limit.subsec_nanos() == 0 => {
                write!(f, "timed out: no response for {} s", limit.as_secs())
            }
            Self::TimedOut(limit) => {
                write!(f, "timed out: no response for {} ms", limit.as_millis())
            }
            Self::Cancelled => write!(f, "Operation cancelled"),
        }
    }
}

impl std::error::Error for Unanswered {}

/// Await a filesystem call, giving up after `limit` (`None`: never) or as soon as the
/// job is cancelled. The OS call itself cannot be stopped: it stays on its blocking
/// thread until the system answers, but the worker is free again.
pub(crate) async fn bounded<F: Future>(
    limit: Option<Duration>,
    cancel_token: &CancellationToken,
    future: F,
) -> std::result::Result<F::Output, Unanswered> {
    let answer = async {
        match limit {
            Some(limit) => tokio::time::timeout(limit, future)
                .await
                .map_err(|_| Unanswered::TimedOut(limit)),
            None => Ok(future.await),
        }
    };
    tokio::select! {
        biased;
        _ = cancel_token.cancelled() => Err(Unanswered::Cancelled),
        answered = answer => answered,
    }
}

/// How long one step of a directory listing may stay unanswered unless configured
/// otherwise (`DirectoryReadTimeoutMs`).
pub(crate) const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Longest silence a directory listing waits through; `None` = no limit.
pub(super) struct ReadLimit(pub(super) Option<Duration>);

impl Default for ReadLimit {
    fn default() -> Self {
        Self(Some(DEFAULT_READ_TIMEOUT))
    }
}

impl ReadLimit {
    /// One filesystem call of a directory listing, under the read limit.
    pub(super) async fn answer<T>(
        &self,
        cancel_token: &CancellationToken,
        call: impl Future<Output = T>,
    ) -> std::result::Result<T, Unanswered> {
        bounded(self.0, cancel_token, call).await
    }

    /// Look through a link for display. After one timeout `follow` is cleared, so a
    /// directory full of links to a dead host waits for it once, not once per link.
    pub(super) async fn follow_link<T>(
        &self,
        follow: &mut bool,
        cancel_token: &CancellationToken,
        call: impl Future<Output = std::io::Result<T>>,
    ) -> Result<Option<T>> {
        if !*follow {
            return Ok(None);
        }
        match self.answer(cancel_token, call).await {
            Ok(answered) => Ok(answered.ok()),
            Err(Unanswered::TimedOut(_)) => {
                *follow = false;
                Ok(None)
            }
            Err(cancelled) => Err(cancelled.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn never_answers(limit: Option<Duration>, cancel: &CancellationToken) -> Unanswered {
        match bounded(limit, cancel, std::future::pending::<()>()).await {
            Ok(()) => panic!("a pending future cannot answer"),
            Err(unanswered) => unanswered,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_never_answers_times_out() {
        let limit = Some(Duration::from_secs(30));

        let unanswered = never_answers(limit, &CancellationToken::new()).await;

        assert_eq!(unanswered.to_string(), "timed out: no response for 30 s");
    }

    #[tokio::test]
    async fn cancelling_releases_a_call_that_never_answers() {
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        tokio::spawn(async move { canceller.cancel() });

        let unanswered = tokio::time::timeout(Duration::from_secs(1), never_answers(None, &cancel))
            .await
            .expect("cancellation returns at once");

        assert!(matches!(unanswered, Unanswered::Cancelled));
    }

    #[tokio::test(start_paused = true)]
    async fn no_limit_never_times_out() {
        let cancel = CancellationToken::new();

        let waited =
            tokio::time::timeout(Duration::from_secs(24 * 3600), never_answers(None, &cancel))
                .await;

        assert!(waited.is_err(), "still waiting after a day");
    }

    #[tokio::test(start_paused = true)]
    async fn links_are_not_followed_again_after_one_timeout() {
        let read_limit = ReadLimit::default();
        let cancel = CancellationToken::new();
        let mut follow = true;

        let first = read_limit
            .follow_link(
                &mut follow,
                &cancel,
                std::future::pending::<std::io::Result<()>>(),
            )
            .await;
        assert!(matches!(first, Ok(None)), "shown like a broken link");
        assert!(!follow);

        // Even one that would answer: the listing no longer asks.
        let second = read_limit
            .follow_link(&mut follow, &cancel, std::future::ready(Ok(())))
            .await;
        assert!(matches!(second, Ok(None)));
    }
}
