//! Retries for cloud AI calls. Overload (503/529), rate limits (429), gateway errors and dropped connections are
//! temporary: the call is repeated with growing pauses (~1 minute in all) before it fails. Anything else (bad key, bad
//! request) fails at once. When retries run out, the error says in plain words what happened.

use std::time::Duration;

use super::{AiError, Result};
use crate::tr;

const TRANSIENT: [u16; 7] = [408, 429, 500, 502, 503, 504, 529];
const DELAYS: [u64; 5] = [2, 5, 10, 20, 30];

/// HTTP status of a temporary failure, 0 for the network; None = not worth repeating.
fn transient(e: &AiError) -> Option<u16> {
    match e {
        AiError::Http { status, .. } if TRANSIENT.contains(status) => Some(*status),
        AiError::Network(_) => Some(0),
        _ => None,
    }
}

fn explain(provider: &str, status: u16, attempts: usize) -> String {
    let what = match status {
        503 | 529 => tr!("retry.overloaded", provider = provider, status = status),
        429 => tr!("retry.rate_limited", provider = provider),
        0 => tr!("retry.offline", provider = provider),
        _ => tr!("retry.unavailable", provider = provider, status = status),
    };
    let seconds: u64 = DELAYS[..attempts - 1].iter().sum();
    tr!("retry.gave_up", what = what, attempts = attempts, seconds = seconds)
}

/// Repeat `f` on temporary failures; `cancelled` is asked while waiting.
pub fn with_retry<T>(provider: &str, cancelled: &dyn Fn() -> bool, mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let attempts = DELAYS.len() + 1;
    for attempt in 1..=attempts {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => {
                let Some(status) = transient(&e) else { return Err(e) };
                if attempt == attempts {
                    return Err(AiError::Unavailable(explain(provider, status, attempts)));
                }
                let delay = DELAYS[attempt - 1];
                tracing::warn!("{provider}: {}, retry {attempt}/{} in {delay}s", if status == 0 { "network error".into() } else { status.to_string() }, attempts - 1);
                for _ in 0..delay * 2 {
                    if cancelled() {
                        return Err(AiError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
    }
    unreachable!()
}

/// A streamed answer, retried like with_retry until its first piece arrives; once text has been shown, an error ends
/// the answer instead of starting it over.
pub fn stream_with_retry(
    provider: &str,
    mut make: impl FnMut(&mut dyn FnMut(&str)) -> Result<()>,
    on_piece: &mut dyn FnMut(&str),
) -> Result<()> {
    let mut shown = false;
    with_retry(provider, &|| false, || {
        let result = make(&mut |piece: &str| {
            shown = true;
            on_piece(piece)
        });
        match result {
            Err(e) if shown => Err(AiError::Other(e.to_string())), // not repeated: part of the answer is on screen
            other => other,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_errors_fail_at_once() {
        let mut calls = 0;
        let r: Result<()> = with_retry("X", &|| false, || {
            calls += 1;
            Err(AiError::Http { status: 401, message: "bad key".into() })
        });
        assert!(matches!(r, Err(AiError::Http { status: 401, .. })));
        assert_eq!(calls, 1);
    }

    #[test]
    fn cancel_stops_the_wait() {
        let r: Result<()> = with_retry("X", &|| true, || Err(AiError::Http { status: 503, message: String::new() }));
        assert!(matches!(r, Err(AiError::Cancelled)));
    }
}
