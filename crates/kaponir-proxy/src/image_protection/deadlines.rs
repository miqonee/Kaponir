//! Each file gets its own active-processing budget. Waiting for other files or a
//! request slot is not charged to that file. A separate wall clock still bounds
//! the entire request, including shared setup and storage.
use super::{Failure, Settings};
use serde::{Deserialize, Serialize};
use std::{future::Future, time::Duration};
use tokio::time::Instant;

const PHOTO_DEFAULT: u64 = 20_000;
const PDF_DEFAULT: u64 = 40_000;
pub(super) const QUEUE_TIMEOUT: Duration = Duration::from_secs(20);
const SHARED_OVERHEAD: Duration = Duration::from_secs(5);
const MAX_REQUEST: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TimeoutScope {
    Queue,
    Photo,
    Pdf,
    Worker,
    Request,
}

impl TimeoutScope {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Worker => "The OCR worker timed out recognizing a raster.",
            Self::Queue => "Timed out waiting for an attachment protection slot. Retry later.",
            Self::Photo => "This photo exceeded the per-photo protection timeout.",
            Self::Pdf => "This PDF exceeded the protection timeout for the entire document.",
            Self::Request => "The complete attachment request exceeded its time limit.",
        }
    }
}

impl Settings {
    // Only old settings have timeout_ms. Preserve their actual timing (including
    // any non-default value); unrelated edits and an upgrade must not widen it.
    pub(super) fn resolve_timeouts(mut self) -> Self {
        self.photo_timeout_ms
            .get_or_insert(self.timeout_ms.unwrap_or(PHOTO_DEFAULT));
        self.pdf_timeout_ms.get_or_insert(
            self.timeout_ms
                .map_or(PDF_DEFAULT, |ms| ms.saturating_mul(2).min(60_000)),
        );
        self
    }

    pub(super) fn valid_timeouts(&self) -> bool {
        self.timeout_ms.is_none_or(|n| (250..=60_000).contains(&n))
            && self
                .photo_timeout_ms
                .is_none_or(|n| (250..=60_000).contains(&n))
            && self
                .pdf_timeout_ms
                .is_none_or(|n| (250..=180_000).contains(&n))
    }

    pub(super) fn separate_file_timeout(&self, pdf: bool) -> Duration {
        let ms = if pdf {
            self.pdf_timeout_ms.unwrap_or(PDF_DEFAULT)
        } else {
            self.photo_timeout_ms.unwrap_or(PHOTO_DEFAULT)
        };
        Duration::from_millis(ms)
    }

    pub(super) fn vision_check_timeout(&self) -> Duration {
        self.timeout_ms
            .map_or_else(|| self.separate_file_timeout(false), Duration::from_millis)
    }

    pub(super) fn request_timeout(&self, photos: usize, pdfs: usize) -> Duration {
        if let Some(ms) = self.timeout_ms {
            return Duration::from_millis(if pdfs == 0 { ms } else { (ms * 2).min(60_000) });
        }
        (QUEUE_TIMEOUT
            + SHARED_OVERHEAD
            + self.separate_file_timeout(false) * photos.min(super::MAX_IMAGES) as u32
            + self.separate_file_timeout(true) * pdfs.min(super::MAX_IMAGES) as u32)
            .min(MAX_REQUEST)
    }
}

#[derive(Clone, Copy)]
pub(super) enum FileBudget {
    Legacy {
        worker_ms: u64,
    },
    Separate {
        remaining: Duration,
        scope: TimeoutScope,
    },
}

impl FileBudget {
    pub(super) async fn run<T, F>(self, work: impl FnOnce(RasterBudget) -> F) -> Result<T, Failure>
    where
        F: Future<Output = Result<T, Failure>>,
    {
        match self {
            // Legacy batches have only the enclosing request deadline. In
            // particular, a photo can use the longer elapsed budget of a batch
            // that contains a PDF. Do not add a per-file timer until opt-in.
            Self::Legacy { worker_ms } => work(RasterBudget::Fixed(worker_ms)).await,
            Self::Separate { remaining, scope } => {
                let deadline = Instant::now() + remaining;
                bounded_until(deadline, scope, work(RasterBudget::Until(deadline))).await
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum RasterBudget {
    Fixed(u64),
    Until(Instant),
}

impl RasterBudget {
    pub(super) fn worker_timeout_ms(self) -> u64 {
        match self {
            // Keep exactly the old raw header even when the batch clock is
            // about to run out. The enclosing timeout still cancels the call.
            Self::Fixed(ms) => ms,
            Self::Until(deadline) => {
                // The worker's minimum may exceed what is left. The file
                // deadline still cancels the call on the proxy.
                let remaining = deadline.saturating_duration_since(Instant::now());
                remaining.as_millis().clamp(250, 60_000) as u64
            }
        }
    }
}

pub(super) async fn bounded<T>(
    timeout: Duration,
    scope: TimeoutScope,
    future: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    bounded_until(Instant::now() + timeout, scope, future).await
}

async fn bounded_until<T>(
    end: Instant,
    scope: TimeoutScope,
    future: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    if Instant::now() >= end {
        return Err(Failure::timeout(scope));
    }
    let result = tokio::time::timeout_at(end, future).await;
    // timeout_at polls the future first, so don't accept a result that finished
    // late without yielding. Never pass a partial batch to the chat provider.
    if Instant::now() >= end {
        return Err(Failure::timeout(scope));
    }
    result.unwrap_or_else(|_| Err(Failure::timeout(scope)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_request_caps_survive_vault_and_json_roundtrips() {
        for old in [250, 20_000, 45_000, 60_000] {
            let old_json = serde_json::json!({ "timeout_ms": old }).to_string();
            let settings = serde_json::from_str::<Settings>(&old_json)
                .unwrap()
                .resolve_timeouts();
            let roundtrip =
                serde_json::from_slice::<Settings>(&serde_json::to_vec(&settings).unwrap())
                    .unwrap()
                    .resolve_timeouts();
            assert_eq!(roundtrip, settings);
            assert_eq!(roundtrip.request_timeout(5, 0).as_millis(), old as u128);
            assert_eq!(
                roundtrip.separate_file_timeout(false).as_millis(),
                old as u128
            );
            assert_eq!(
                roundtrip.request_timeout(4, 1),
                roundtrip.separate_file_timeout(true)
            );
            assert_eq!(
                roundtrip.separate_file_timeout(true).as_millis(),
                (2 * old as u128).min(60_000)
            );
            let both = Settings {
                photo_timeout_ms: Some(750),
                pdf_timeout_ms: Some(1250),
                ..roundtrip
            };
            assert_eq!(both.vision_check_timeout().as_millis(), old as u128);
            assert_eq!(
                both.request_timeout(1, 1).as_millis(),
                (2 * old as u128).min(60_000)
            );
        }
    }

    #[test]
    fn typed_defaults_and_aggregate_are_independent() {
        let s = Settings::default().resolve_timeouts();
        assert_eq!(s.request_timeout(5, 1), Duration::from_secs(165));
        assert_eq!(s.request_timeout(5, 0), Duration::from_secs(125));
        assert_eq!(s.separate_file_timeout(false), Duration::from_secs(20));
        assert_eq!(s.separate_file_timeout(true), Duration::from_secs(40));
        assert_eq!(s.vision_check_timeout(), Duration::from_secs(20));
        let max = Settings {
            photo_timeout_ms: Some(60_000),
            pdf_timeout_ms: Some(180_000),
            ..s
        };
        assert!(max.valid_timeouts());
        assert_eq!(max.request_timeout(7, 1), MAX_REQUEST);
        for (photo, pdf) in [(249, 1_000), (60_001, 1_000), (1_000, 0), (1_000, 180_001)] {
            assert!(
                !Settings {
                    photo_timeout_ms: Some(photo),
                    pdf_timeout_ms: Some(pdf),
                    ..max.clone()
                }
                .valid_timeouts()
            );
        }
    }
}
