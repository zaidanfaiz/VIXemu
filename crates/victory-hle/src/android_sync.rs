//! Portable condition-variable synchronization primitives for Android HLE.
//!
//! Guest worker threads (16+ concurrent threads in a console job system) rely
//! on Win32 manual-reset and auto-reset events (`CreateEvent`, `SetEvent`,
//! `ResetEvent`, `WaitForSingleObject`). Backing them with real `Condvar`s
//! avoids busy-wait pile-ups on mobile cores.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Outcome of waiting on a guest synchronization object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    Signaled,
    TimedOut,
    InvalidHandle,
}

#[derive(Debug)]
struct EventState {
    signaled: bool,
    manual_reset: bool,
}

#[derive(Debug)]
struct Event {
    inner: Mutex<EventState>,
    cv: Condvar,
}

impl Event {
    fn new(manual_reset: bool, initial_state: bool) -> Self {
        Self {
            inner: Mutex::new(EventState {
                signaled: initial_state,
                manual_reset,
            }),
            cv: Condvar::new(),
        }
    }

    fn set(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.signaled = true;
        if guard.manual_reset {
            self.cv.notify_all();
        } else {
            self.cv.notify_one();
        }
    }

    fn reset(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.signaled = false;
    }

    fn wait(&self, timeout: Option<Duration>) -> WaitResult {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.signaled {
            if !guard.manual_reset {
                guard.signaled = false;
            }
            return WaitResult::Signaled;
        }
        let Some(limit) = timeout else {
            while !guard.signaled {
                guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if !guard.manual_reset {
                guard.signaled = false;
            }
            return WaitResult::Signaled;
        };
        if limit.is_zero() {
            return WaitResult::TimedOut;
        }
        let deadline = Instant::now() + limit;
        while !guard.signaled {
            let now = Instant::now();
            if now >= deadline {
                return WaitResult::TimedOut;
            }
            let remaining = deadline - now;
            let (next_guard, result) = self
                .cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if guard.signaled {
                break;
            }
            if result.timed_out() {
                return WaitResult::TimedOut;
            }
        }
        if !guard.manual_reset {
            guard.signaled = false;
        }
        WaitResult::Signaled
    }
}

/// Thread-safe handle table of guest Win32/GDK events.
#[derive(Default)]
pub struct EventTable {
    inner: Mutex<EventTableInner>,
}

#[derive(Default)]
struct EventTableInner {
    next_handle: u64,
    events: HashMap<u64, Arc<Event>>,
}

impl EventTable {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(EventTableInner {
                next_handle: 1,
                events: HashMap::new(),
            }),
        }
    }

    /// Creates a new event handle (`manual_reset`, `initial_state`).
    pub fn create(&self, manual_reset: bool, initial_state: bool) -> u64 {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.next_handle == 0 {
            guard.next_handle = 1;
        }
        let handle = guard.next_handle;
        guard.next_handle = guard.next_handle.wrapping_add(1).max(1);
        guard
            .events
            .insert(handle, Arc::new(Event::new(manual_reset, initial_state)));
        handle
    }

    pub fn set(&self, handle: u64) -> bool {
        let event = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.events.get(&handle).cloned()
        };
        let Some(event) = event else {
            return false;
        };
        event.set();
        true
    }

    pub fn reset(&self, handle: u64) -> bool {
        let event = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.events.get(&handle).cloned()
        };
        let Some(event) = event else {
            return false;
        };
        event.reset();
        true
    }

    pub fn wait(&self, handle: u64, timeout: Option<Duration>) -> WaitResult {
        let event = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.events.get(&handle).cloned()
        };
        let Some(event) = event else {
            return WaitResult::InvalidHandle;
        };
        event.wait(timeout)
    }

    pub fn close(&self, handle: u64) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.events.remove(&handle).is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use super::{EventTable, WaitResult};

    #[test]
    fn auto_reset_event_consumes_signal_on_first_wait() {
        let table = EventTable::new();
        let h = table.create(false, true);
        assert_eq!(table.wait(h, Some(Duration::ZERO)), WaitResult::Signaled);
        assert_eq!(table.wait(h, Some(Duration::ZERO)), WaitResult::TimedOut);
        assert!(table.close(h));
        assert_eq!(table.wait(h, Some(Duration::ZERO)), WaitResult::InvalidHandle);
    }

    #[test]
    fn manual_reset_event_wakes_multiple_threads_until_reset() {
        let table = Arc::new(EventTable::new());
        let h = table.create(true, false);

        let mut workers = Vec::new();
        for _ in 0..4 {
            let t = Arc::clone(&table);
            workers.push(thread::spawn(move || {
                t.wait(h, Some(Duration::from_secs(2)))
            }));
        }

        thread::sleep(Duration::from_millis(20));
        assert!(table.set(h));

        for worker in workers {
            assert_eq!(worker.join().unwrap(), WaitResult::Signaled);
        }
        assert_eq!(table.wait(h, Some(Duration::ZERO)), WaitResult::Signaled);
        assert!(table.reset(h));
        assert_eq!(table.wait(h, Some(Duration::ZERO)), WaitResult::TimedOut);
    }
}
