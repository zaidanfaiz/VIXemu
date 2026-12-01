//! Portable condition-variable synchronization primitives for Android HLE.
//!
//! Guest worker threads (16+ concurrent threads in a console job system) rely
//! on Win32 manual-reset and auto-reset events (`CreateEvent`, `SetEvent`,
//! `ResetEvent`, `WaitForSingleObject`). Backing them with real `Condvar`s
//! avoids busy-wait pile-ups on mobile cores.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// Outcome of waiting on a guest synchronization object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    Signaled,
    TimedOut,
    InvalidHandle,
}

#[derive(Debug)]
enum SyncState {
    Event { signaled: bool, manual_reset: bool },
    Semaphore { count: i64, max_count: i64 },
}

impl SyncState {
    fn is_signaled(&self) -> bool {
        match *self {
            Self::Event { signaled, .. } => signaled,
            Self::Semaphore { count, .. } => count > 0,
        }
    }

    fn consume_signal(&mut self) {
        match self {
            Self::Event { signaled, manual_reset } => {
                if !*manual_reset {
                    *signaled = false;
                }
            }
            Self::Semaphore { count, .. } => {
                if *count > 0 {
                    *count -= 1;
                }
            }
        }
    }
}

#[derive(Debug)]
struct Event {
    inner: Mutex<SyncState>,
    cv: Condvar,
}

impl Event {
    fn new(manual_reset: bool, initial_state: bool) -> Self {
        Self {
            inner: Mutex::new(SyncState::Event {
                signaled: initial_state,
                manual_reset,
            }),
            cv: Condvar::new(),
        }
    }

    fn new_semaphore(initial_count: i32, max_count: i32) -> Self {
        let max_c = i64::from(max_count.max(1));
        let init_c = i64::from(initial_count.max(0)).min(max_c);
        Self {
            inner: Mutex::new(SyncState::Semaphore {
                count: init_c,
                max_count: max_c,
            }),
            cv: Condvar::new(),
        }
    }

    fn set(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *guard {
            SyncState::Event { signaled, manual_reset } => {
                *signaled = true;
                if *manual_reset {
                    self.cv.notify_all();
                } else {
                    self.cv.notify_one();
                }
            }
            SyncState::Semaphore { count, max_count } => {
                if *count < *max_count {
                    *count += 1;
                    self.cv.notify_one();
                }
            }
        }
    }

    fn reset(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let SyncState::Event { signaled, .. } = &mut *guard {
            *signaled = false;
        }
    }

    fn release_semaphore(&self, release_count: i32) -> Option<i32> {
        if release_count <= 0 {
            return None;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let SyncState::Semaphore { count, max_count } = &mut *guard {
            let prev = *count;
            let next = prev.checked_add(i64::from(release_count))?;
            if next > *max_count {
                return None;
            }
            *count = next;
            if release_count == 1 {
                self.cv.notify_one();
            } else {
                self.cv.notify_all();
            }
            Some(prev.clamp(0, i64::from(i32::MAX)) as i32)
        } else {
            None
        }
    }

    fn wait(&self, timeout: Option<Duration>) -> WaitResult {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_signaled() {
            guard.consume_signal();
            return WaitResult::Signaled;
        }
        let Some(limit) = timeout else {
            while !guard.is_signaled() {
                guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            guard.consume_signal();
            return WaitResult::Signaled;
        };
        if limit.is_zero() {
            return WaitResult::TimedOut;
        }
        let deadline = Instant::now() + limit;
        while !guard.is_signaled() {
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
            if guard.is_signaled() {
                break;
            }
            if result.timed_out() {
                return WaitResult::TimedOut;
            }
        }
        guard.consume_signal();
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

    /// Creates a new semaphore handle (`initial_count`, `max_count`).
    pub fn create_semaphore(&self, initial_count: i32, max_count: i32) -> u64 {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.next_handle == 0 {
            guard.next_handle = 1;
        }
        let handle = guard.next_handle;
        guard.next_handle = guard.next_handle.wrapping_add(1).max(1);
        guard.events.insert(
            handle,
            Arc::new(Event::new_semaphore(initial_count, max_count)),
        );
        handle
    }

    pub fn release_semaphore(&self, handle: u64, release_count: i32) -> Option<i32> {
        let event = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.events.get(&handle).cloned()
        }?;
        event.release_semaphore(release_count)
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


/// Recursive mutex backing guest Win32 `CRITICAL_SECTION` and `SRWLOCK` addresses.
#[derive(Default)]
struct RecursiveLock {
    state: Mutex<(Option<ThreadId>, u32)>,
    cv: Condvar,
}

impl RecursiveLock {
    fn enter(&self) {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(owner) = guard.0 {
            if owner == me {
                guard.1 = guard.1.saturating_add(1);
                return;
            }
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        guard.0 = Some(me);
        guard.1 = 1;
    }

    fn try_enter(&self) -> bool {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match guard.0 {
            None => {
                guard.0 = Some(me);
                guard.1 = 1;
                true
            }
            Some(owner) if owner == me => {
                guard.1 = guard.1.saturating_add(1);
                true
            }
            Some(_) => false,
        }
    }

    fn leave(&self) {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0 == Some(me) {
            if guard.1 <= 1 {
                guard.0 = None;
                guard.1 = 0;
                self.cv.notify_one();
            } else {
                guard.1 -= 1;
            }
        }
    }
}

/// Thread-safe table of guest Win32 critical sections & SRW locks keyed by guest VA.
#[derive(Default)]
pub struct CriticalSectionTable {
    locks: Mutex<HashMap<u64, Arc<RecursiveLock>>>,
}

impl CriticalSectionTable {
    pub fn new() -> Self {
        Self::default()
    }

    fn get_or_create(&self, addr: u64) -> Arc<RecursiveLock> {
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(guard.entry(addr).or_insert_with(|| Arc::new(RecursiveLock::default())))
    }

    pub fn enter(&self, addr: u64) {
        if addr == 0 {
            return;
        }
        let lock = self.get_or_create(addr);
        lock.enter();
    }

    pub fn try_enter(&self, addr: u64) -> bool {
        if addr == 0 {
            return true;
        }
        let lock = self.get_or_create(addr);
        lock.try_enter()
    }

    pub fn leave(&self, addr: u64) {
        if addr == 0 {
            return;
        }
        let lock = {
            let guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&addr).cloned()
        };
        if let Some(l) = lock {
            l.leave();
        }
    }

    pub fn delete(&self, addr: u64) {
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&addr);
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
