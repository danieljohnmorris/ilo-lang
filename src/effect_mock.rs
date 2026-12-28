//! Deterministic thread-local effect mocks for shadow `test` evaluation
//! (inspired by Blood/Ship effect handlers).
//!
//! Mocks are strictly scoped via an RAII [`EffectMocksGuard`]: once dropped,
//! the previous mock state (default `None`) is restored so test fixtures can
//! never leak into production evaluation.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

/// Deterministic in-memory mock bindings for side-effectful capabilities.
#[derive(Debug, Clone, Default)]
pub struct EffectMocks {
    /// In-memory `/fs` map (`path -> contents`).
    pub fs: HashMap<String, String>,
    /// Canned `/http` response map (`url -> body`).
    pub http: HashMap<String, String>,
    /// Fixed `/time` clock in milliseconds since Unix epoch.
    pub time_now_ms: Option<i64>,
    /// Deterministic `/rand` sequence popped in FIFO order.
    pub rand_seq: VecDeque<f64>,
}

impl EffectMocks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_fs(mut self, path: impl Into<String>, content: impl Into<String>) -> Self {
        self.fs.insert(path.into(), content.into());
        self
    }

    pub fn with_http(mut self, url: impl Into<String>, body: impl Into<String>) -> Self {
        self.http.insert(url.into(), body.into());
        self
    }

    pub fn with_time_ms(mut self, now_ms: i64) -> Self {
        self.time_now_ms = Some(now_ms);
        self
    }

    pub fn with_rand_seq(mut self, values: impl IntoIterator<Item = f64>) -> Self {
        self.rand_seq = values.into_iter().collect();
        self
    }
}

thread_local! {
    static ACTIVE_MOCKS: RefCell<Option<EffectMocks>> = const { RefCell::new(None) };
}

/// RAII guard restoring the previous thread-local [`EffectMocks`] on drop.
pub struct EffectMocksGuard {
    prev: Option<EffectMocks>,
}

impl Drop for EffectMocksGuard {
    fn drop(&mut self) {
        ACTIVE_MOCKS.with(|cell| {
            *cell.borrow_mut() = self.prev.take();
        });
    }
}

/// Install `mocks` on the current thread until the returned guard is dropped.
pub fn enter_effect_mocks(mocks: EffectMocks) -> EffectMocksGuard {
    let prev = ACTIVE_MOCKS.with(|cell| cell.borrow_mut().replace(mocks));
    EffectMocksGuard { prev }
}

/// Returns `true` if deterministic effect mocks are currently active.
pub fn is_active() -> bool {
    ACTIVE_MOCKS.with(|cell| cell.borrow().is_some())
}

/// Read from the active in-memory `/fs` mock, if active and present.
pub fn fs_read(path: &str) -> Option<String> {
    ACTIVE_MOCKS.with(|cell| cell.borrow().as_ref().and_then(|m| m.fs.get(path).cloned()))
}

/// Write to the active in-memory `/fs` mock. Returns `true` if intercepted.
pub fn fs_write(path: &str, content: String) -> bool {
    ACTIVE_MOCKS.with(|cell| {
        if let Some(m) = cell.borrow_mut().as_mut() {
            m.fs.insert(path.to_string(), content);
            true
        } else {
            false
        }
    })
}

/// Look up a canned `/http` response body for `url`.
pub fn http_get(url: &str) -> Option<String> {
    ACTIVE_MOCKS.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|m| m.http.get(url).cloned())
    })
}

/// Return the fixed `/time` timestamp in milliseconds, if configured.
pub fn time_now_ms() -> Option<i64> {
    ACTIVE_MOCKS.with(|cell| cell.borrow().as_ref().and_then(|m| m.time_now_ms))
}

/// Pop the next deterministic `/rand` value, if configured and non-empty.
pub fn rand_next() -> Option<f64> {
    ACTIVE_MOCKS.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .and_then(|m| m.rand_seq.pop_front())
    })
}
