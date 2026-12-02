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

    fn leave_all(&self) -> u32 {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0 == Some(me) {
            let depth = guard.1;
            guard.0 = None;
            guard.1 = 0;
            self.cv.notify_one();
            depth
        } else {
            0
        }
    }

    fn reenter(&self, depth: u32) {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(owner) = guard.0 {
            if owner == me {
                guard.1 = guard.1.saturating_add(depth.max(1));
                return;
            }
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        guard.0 = Some(me);
        guard.1 = depth.max(1);
    }
}

/// Generation-counted condition variable backing Win32 `CONDITION_VARIABLE` addresses.
#[derive(Default)]
struct GuestCondVar {
    seq: Mutex<u64>,
    cv: Condvar,
}

/// Thread-safe table of guest Win32 critical sections, SRW locks, and condition variables keyed by guest VA.
#[derive(Default)]
pub struct CriticalSectionTable {
    locks: Mutex<HashMap<u64, Arc<RecursiveLock>>>,
    condvars: Mutex<HashMap<u64, Arc<GuestCondVar>>>,
}

impl CriticalSectionTable {
    pub fn new() -> Self {
        Self::default()
    }

    fn get_or_create(&self, addr: u64) -> Arc<RecursiveLock> {
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(guard.entry(addr).or_insert_with(|| Arc::new(RecursiveLock::default())))
    }

    fn get_or_create_cv(&self, addr: u64) -> Arc<GuestCondVar> {
        let mut guard = self.condvars.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(guard.entry(addr).or_insert_with(|| Arc::new(GuestCondVar::default())))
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

    /// Atomically releases `lock_addr`, waits on `cv_addr` until woken or `timeout_ms`
    /// elapses, and re-acquires `lock_addr` before returning.
    ///
    /// Returns `true` if woken (or if `timeout_ms == u32::MAX` spurious-wake capped at 50 ms),
    /// and `false` if a finite timeout expired without a wake signal.
    pub fn sleep_cv(&self, cv_addr: u64, lock_addr: u64, timeout_ms: u64) -> bool {
        let cv = self.get_or_create_cv(cv_addr);
        let lock = if lock_addr != 0 {
            Some(self.get_or_create(lock_addr))
        } else {
            None
        };

        let mut seq_guard = cv.seq.lock().unwrap_or_else(|e| e.into_inner());
        let initial_seq = *seq_guard;

        // Release CS/SRW while still holding cv.seq so no Wake* call can race ahead of wait().
        let depth = lock.as_ref().map(|l| l.leave_all()).unwrap_or(0);

        let infinite = timeout_ms == u64::from(u32::MAX);
        let wait_dur = if infinite {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(timeout_ms.min(50))
        };

        let woken = if wait_dur.is_zero() {
            false
        } else {
            let deadline = Instant::now() + wait_dur;
            loop {
                if *seq_guard != initial_seq {
                    break true;
                }
                let now = Instant::now();
                if now >= deadline {
                    break false;
                }
                let (next, res) = cv
                    .cv
                    .wait_timeout(seq_guard, deadline - now)
                    .unwrap_or_else(|e| e.into_inner());
                seq_guard = next;
                if *seq_guard != initial_seq {
                    break true;
                }
                if res.timed_out() {
                    break false;
                }
            }
        };

        // Drop cv.seq BEFORE re-acquiring lock_addr to preserve strict lock order.
        drop(seq_guard);
        if let Some(l) = lock {
            l.reenter(depth);
        }
        woken || infinite
    }

    pub fn wake_cv_one(&self, cv_addr: u64) {
        let cv = self.get_or_create_cv(cv_addr);
        let mut guard = cv.seq.lock().unwrap_or_else(|e| e.into_inner());
        *guard = guard.wrapping_add(1);
        cv.cv.notify_one();
    }

    pub fn wake_cv_all(&self, cv_addr: u64) {
        let cv = self.get_or_create_cv(cv_addr);
        let mut guard = cv.seq.lock().unwrap_or_else(|e| e.into_inner());
        *guard = guard.wrapping_add(1);
        cv.cv.notify_all();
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

    #[test]
    fn sleep_cv_releases_critical_section_and_wakes_on_signal() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use super::CriticalSectionTable;

        let table = Arc::new(CriticalSectionTable::new());
        let ready = Arc::new(AtomicBool::new(false));
        let cs_va = 0x146e04e00u64;
        let cv_va = 0x146e04df0u64;

        let t2 = Arc::clone(&table);
        let r2 = Arc::clone(&ready);
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            t2.enter(cs_va);
            r2.store(true, Ordering::Release);
            t2.wake_cv_all(cv_va);
            t2.leave(cs_va);
        });

        table.enter(cs_va);
        while !ready.load(Ordering::Acquire) {
            assert!(table.sleep_cv(cv_va, cs_va, u64::from(u32::MAX)));
        }
        table.leave(cs_va);
        worker.join().unwrap();
        assert!(ready.load(Ordering::Acquire));
    }
}
