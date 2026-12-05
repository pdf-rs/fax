//! Zero-dependency cooperative cancellation — owned, storable, clone-cheap.
//!
//! Follows the [`enough` zero-dep cancellation pattern](https://github.com/imazen/enough/blob/main/ZERO-DEP.md)
//! so `fax` supports cooperative cancellation without adding any external
//! dependency. [`StopCheck`] is an owned, `'static`, clone-cheap handle stored
//! directly in [`crate::unified::DecodeOptions::with_stop`] (defaulting to
//! [`StopCheck::none()`], which is zero-cost and non-allocating).
//!
//! Callers using `enough`, a raw `Arc<AtomicBool>`, `tokio_util::CancellationToken`,
//! or any other source can bridge in a single closure.
//!
//! # Layout and cost
//!
//! [`StopCheck`] is two pointer widths (`16` bytes on 64-bit targets;
//! niche-optimized `Option<Arc<dyn Fn>>`):
//!
//! - [`StopCheck::none()`] — zero allocations, `const`, `check()` is a single
//!   predicted branch returning `Ok(())`.
//! - [`StopCheck::new`] / [`StopCheck::from_flag`] / [`StopCheck::from_atomic`] —
//!   one `Arc` allocation at construction, clone-cheap thereafter (refcount bump).
//! - [`StopCheck::maybe`] / [`StopCheck::maybe_flag`] — skips the `Arc`
//!   allocation when `None` (pairs naturally with `may_stop().then(...)`).

use alloc::sync::Arc;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

/// Owned cooperative-cancellation check.
///
/// Clone-cheap (`Arc` refcount), storable (`'static`, no lifetime parameters),
/// and bridgeable from any cancellation source (`enough`, `Arc<AtomicBool>`,
/// `tokio_util::CancellationToken`, etc.) via a closure.
///
/// Pass via [`crate::unified::DecodeOptions::with_stop`]. Defaults to
/// [`StopCheck::none()`] (zero allocations, zero overhead).
#[derive(Clone, Default)]
pub struct StopCheck {
    inner: Option<Arc<dyn Fn() -> Result<(), StopReason> + Send + Sync>>,
}

impl StopCheck {
    /// A `StopCheck` that never fires. No allocation, no runtime cost.
    ///
    /// This is the default value and is `const`:
    ///
    /// ```rust
    /// use fax::unified::StopCheck;
    ///
    /// const NONE: StopCheck = StopCheck::none();
    /// assert!(NONE.check().is_ok());
    /// assert!(!NONE.may_stop());
    /// ```
    #[inline]
    pub const fn none() -> Self {
        Self { inner: None }
    }

    /// Wrap a reason-aware closure.
    ///
    /// The closure returns `Ok(())` to keep going, or `Err(reason)` to stop.
    /// This matches `enough::Stop::check()` directly, so lossless bridging
    /// from `enough` is a single `move || token.check().map_err(...)`. Use
    /// [`StopCheck::from_flag`] or [`StopCheck::from_atomic`] for the common
    /// boolean-flag case.
    ///
    /// ```rust
    /// use fax::unified::{StopCheck, StopReason};
    ///
    /// let stop = StopCheck::new(|| Err(StopReason::TimedOut));
    /// assert_eq!(stop.check(), Err(StopReason::TimedOut));
    /// ```
    #[inline]
    pub fn new<F>(f: F) -> Self
    where
        F: Fn() -> Result<(), StopReason> + Send + Sync + 'static,
    {
        Self {
            inner: Some(Arc::new(f)),
        }
    }

    /// Wrap a bool-returning closure; fires with [`StopReason::Cancelled`]
    /// when it returns `true`.
    ///
    /// ```rust
    /// use fax::unified::{StopCheck, StopReason};
    ///
    /// let stop = StopCheck::from_flag(|| true);
    /// assert_eq!(stop.check(), Err(StopReason::Cancelled));
    /// ```
    #[inline]
    pub fn from_flag<F>(f: F) -> Self
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        Self::new(move || {
            if f() {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        })
    }

    /// Wrap an `Arc<AtomicBool>` — fires with [`StopReason::Cancelled`] when
    /// the flag is `true` (using `Ordering::Relaxed`).
    ///
    /// For `Acquire` ordering or a different [`StopReason`], use
    /// [`StopCheck::from_flag`] or [`StopCheck::new`].
    ///
    /// ```rust
    /// use std::sync::atomic::{AtomicBool, Ordering};
    /// use std::sync::Arc;
    /// use fax::unified::{StopCheck, StopReason};
    ///
    /// let flag = Arc::new(AtomicBool::new(false));
    /// let stop = StopCheck::from_atomic(flag.clone());
    ///
    /// assert!(stop.check().is_ok());
    /// flag.store(true, Ordering::Relaxed);
    /// assert_eq!(stop.check(), Err(StopReason::Cancelled));
    /// ```
    #[inline]
    pub fn from_atomic(flag: Arc<AtomicBool>) -> Self {
        Self::from_flag(move || flag.load(Ordering::Relaxed))
    }

    /// Like [`StopCheck::new`], but `None` collapses to [`StopCheck::none()`],
    /// skipping the `Arc` allocation entirely.
    ///
    /// Pairs naturally with `bool::then` to bridge from sources with a
    /// `may_stop()` check (such as `enough::StopToken`):
    ///
    /// ```rust,ignore
    /// StopCheck::maybe(token.may_stop().then(|| {
    ///     let t = token.clone();
    ///     move || t.check().map_err(map_reason)
    /// }))
    /// ```
    #[inline]
    pub fn maybe<F>(f: Option<F>) -> Self
    where
        F: Fn() -> Result<(), StopReason> + Send + Sync + 'static,
    {
        match f {
            Some(f) => Self::new(f),
            None => Self::none(),
        }
    }

    /// Like [`StopCheck::from_flag`], but `None` collapses to
    /// [`StopCheck::none()`].
    #[inline]
    pub fn maybe_flag<F>(f: Option<F>) -> Self
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        match f {
            Some(f) => Self::from_flag(f),
            None => Self::none(),
        }
    }

    /// Returns `Err(reason)` if the check fires, `Ok(())` otherwise.
    #[inline]
    pub fn check(&self) -> Result<(), StopReason> {
        match &self.inner {
            Some(f) => f(),
            None => Ok(()),
        }
    }

    /// Returns `true` if this check could ever fire (`false` for
    /// [`StopCheck::none()`]).
    #[inline]
    pub fn may_stop(&self) -> bool {
        self.inner.is_some()
    }
}

impl fmt::Debug for StopCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StopCheck")
            .field("may_stop", &self.may_stop())
            .finish()
    }
}

/// Why an operation was stopped.
///
/// Matches the variants and semantics of `enough::StopReason` so error types
/// and bridges are trivially portable between the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StopReason {
    /// Operation was explicitly cancelled.
    Cancelled,
    /// Operation exceeded its deadline.
    TimedOut,
}

impl fmt::Display for StopReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("operation cancelled"),
            Self::TimedOut => f.write_str("operation timed out"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for StopReason {}
