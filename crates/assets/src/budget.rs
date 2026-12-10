use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use thiserror::Error;

use crate::cancel::CancelToken;

const CANCEL_POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone)]
pub struct CpuBudget(Arc<Shared>);

impl CpuBudget {
    #[must_use]
    pub fn new(total_bytes: u64) -> Self {
        Self(Arc::new(Shared {
            total: total_bytes,
            state: Mutex::new(State::default()),
            freed: Condvar::new(),
        }))
    }

    pub fn reserve(&self, bytes: u64, cancel: &CancelToken) -> Result<Reservation, BudgetError> {
        if bytes > self.0.total {
            return Err(BudgetError::TooLarge { requested: bytes, total: self.0.total });
        }
        let mut state = self.lock();
        let mut waiting = false;
        let result = loop {
            if cancel.is_canceled() {
                break Err(BudgetError::Canceled);
            }
            if self.take_if_fits(&mut state, bytes) {
                break Ok(Reservation { budget: self.clone(), bytes });
            }
            if !waiting {
                waiting = true;
                state.waiters = state.waiters.saturating_add(1);
            }
            let (guard, _) = self
                .0
                .freed
                .wait_timeout(state, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
        };
        if waiting {
            state.waiters = state.waiters.saturating_sub(1);
        }
        result
    }

    #[must_use]
    pub fn total(&self) -> u64 {
        self.0.total
    }

    #[must_use]
    pub fn in_use(&self) -> u64 {
        self.lock().used
    }

    #[must_use]
    pub fn has_waiters(&self) -> bool {
        self.lock().waiters > 0
    }

    #[must_use]
    pub fn try_reserve(&self, bytes: u64) -> Option<Reservation> {
        let mut state = self.lock();
        self.take_if_fits(&mut state, bytes).then(|| Reservation { budget: self.clone(), bytes })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_if_fits(&self, state: &mut State, bytes: u64) -> bool {
        match state.used.checked_add(bytes) {
            Some(next) if next <= self.0.total => {
                state.used = next;
                true
            }
            _ => false,
        }
    }

    fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut state = self.lock();
        state.used = state.used.saturating_sub(bytes);
        drop(state);
        self.0.freed.notify_all();
    }
}

#[derive(Debug)]
struct Shared {
    total: u64,
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    used: u64,
    waiters: usize,
}

#[derive(Debug)]
pub struct Reservation {
    budget: CpuBudget,
    bytes: u64,
}

impl Reservation {
    pub fn shrink_to(&mut self, bytes: u64) {
        let target = bytes.min(self.bytes);
        let diff = self.bytes - target;
        self.bytes = target;
        self.budget.release(diff);
    }

    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let bytes = self.bytes;
        self.bytes = 0;
        self.budget.release(bytes);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BudgetError {
    #[error("the job needs {requested} bytes, more than the whole budget of {total} bytes")]
    TooLarge { requested: u64, total: u64 },
    #[error("the job was canceled while waiting for memory")]
    Canceled,
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc::{self, TryRecvError},
        thread,
        time::Instant,
    };

    use super::*;

    fn xorshift64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn reserve_rejects_job_larger_than_budget() {
        let budget = CpuBudget::new(100);
        let cancel = CancelToken::new();
        let err = budget.reserve(101, &cancel).expect_err("oversized job must fail");
        assert_eq!(err, BudgetError::TooLarge { requested: 101, total: 100 });
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn try_reserve_fails_when_budget_is_full() {
        let budget = CpuBudget::new(100);
        let _first = budget.try_reserve(100).expect("full budget reservation succeeds");
        assert!(budget.try_reserve(1).is_none());
        assert_eq!(budget.in_use(), 100);
    }

    #[test]
    fn try_reserve_succeeds_after_release() {
        let budget = CpuBudget::new(100);
        let first = budget.try_reserve(100).expect("full budget reservation succeeds");
        drop(first);
        let second = budget.try_reserve(100);
        assert!(second.is_some());
        assert_eq!(budget.in_use(), 100);
    }

    #[test]
    fn reserve_waits_until_memory_is_released() {
        let budget = CpuBudget::new(100);
        let cancel = CancelToken::new();
        let first = budget.reserve(100, &cancel).expect("full budget reservation succeeds");
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let worker_budget = budget.clone();
        let worker_cancel = cancel.clone();
        let handle = thread::spawn(move || {
            let reservation =
                worker_budget.reserve(60, &worker_cancel).expect("second reservation succeeds");
            acquired_tx.send(()).expect("signal acquired");
            release_rx.recv().expect("wait for release signal");
            drop(reservation);
        });

        assert_eq!(acquired_rx.try_recv(), Err(TryRecvError::Empty));
        drop(first);
        acquired_rx.recv().expect("worker acquires reservation after release");
        assert_eq!(budget.in_use(), 60);
        release_tx.send(()).expect("signal worker to finish");
        handle.join().expect("worker thread joins");
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn reserve_stops_waiting_when_canceled() {
        let budget = CpuBudget::new(100);
        let cancel = CancelToken::new();
        let _first = budget.reserve(100, &cancel).expect("full budget reservation succeeds");

        let worker_budget = budget.clone();
        let worker_cancel = cancel.clone();
        let handle = thread::spawn(move || worker_budget.reserve(1, &worker_cancel));

        cancel.cancel();
        let result = handle.join().expect("worker thread joins");
        assert_eq!(result.expect_err("canceled wait returns error"), BudgetError::Canceled);
    }

    #[test]
    fn canceled_token_fails_even_with_room() {
        let budget = CpuBudget::new(100);
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = budget.reserve(1, &cancel).expect_err("canceled token must fail");
        assert_eq!(err, BudgetError::Canceled);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn reservations_never_exceed_budget() {
        let budget = CpuBudget::new(1000);
        let cancel = CancelToken::new();
        let handles: Vec<_> = (0u64..8)
            .map(|id| {
                let worker_budget = budget.clone();
                let worker_cancel = cancel.clone();
                thread::spawn(move || {
                    let mut state = 0x9e37_79b9_7f4a_7c15u64 ^ (id + 1);
                    for _ in 0..200 {
                        let size = (xorshift64(&mut state) % 400) + 1;
                        let mut reservation =
                            worker_budget.reserve(size, &worker_cancel).expect("reserve succeeds");
                        assert!(worker_budget.in_use() <= worker_budget.total());
                        reservation.shrink_to(size / 2);
                        assert!(worker_budget.in_use() <= worker_budget.total());
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("worker thread joins");
        }
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn has_waiters_reports_a_blocked_reserve() {
        let budget = CpuBudget::new(100);
        let cancel = CancelToken::new();
        let first = budget.reserve(100, &cancel).expect("full budget reservation succeeds");
        let worker_budget = budget.clone();
        let worker_cancel = cancel.clone();
        let handle = thread::spawn(move || worker_budget.reserve(1, &worker_cancel).is_ok());

        let deadline = Instant::now() + Duration::from_secs(10);
        while !budget.has_waiters() {
            if Instant::now() > deadline {
                cancel.cancel();
                panic!("the blocked reserve never registered as a waiter");
            }
            thread::yield_now();
        }
        drop(first);
        assert!(handle.join().expect("worker thread joins"));
        assert!(!budget.has_waiters());
    }

    #[test]
    fn shrink_releases_the_difference() {
        let budget = CpuBudget::new(100);
        let cancel = CancelToken::new();
        let mut reservation = budget.reserve(80, &cancel).expect("reserve succeeds");
        reservation.shrink_to(30);
        assert_eq!(reservation.bytes(), 30);
        assert_eq!(budget.in_use(), 30);
        reservation.shrink_to(50);
        assert_eq!(reservation.bytes(), 30);
        assert_eq!(budget.in_use(), 30);
        drop(reservation);
        assert_eq!(budget.in_use(), 0);
    }
}
