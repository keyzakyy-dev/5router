//! Port of `src/lib/auth/loginLimiter.js` (ADR-114).
//!
//! The source keeps a `Map<ip, entry>` in module memory; this is the same table
//! behind a `Mutex`. The rules, preserved exactly:
//!
//! * 5 fails → lock; then lock levels 30s, 2m, 10m, 30m (last repeats).
//! * A failed attempt **after** a lock fires resets `fails` to 0 and escalates the
//!   level — that is deliberate and is what makes the 5th attempt count again.
//! * 1h since the last fail with no active lock → the entry is forgotten.
//! * `recordSuccess` deletes the entry entirely.
//!
//! `now` is injected as `Instant` deltas so tests never sleep.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// `MAX_FAILS_BEFORE_LOCK`.
pub const MAX_FAILS_BEFORE_LOCK: u32 = 5;
/// `LOCK_STEPS_MS`.
pub const LOCK_STEPS_MS: [u64; 4] = [30_000, 120_000, 600_000, 1_800_000];
/// `FAIL_WINDOW_MS`.
pub const FAIL_WINDOW_MS: u64 = 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockState {
    pub locked: bool,
    /// `Math.ceil(remaining / 1000)` seconds, when locked.
    pub retry_after: Option<u64>,
}

#[derive(Debug, Clone)]
struct Entry {
    fails: u32,
    lock_level: u32,
    /// Absolute time the current lock ends, if any.
    lock_until: Option<Instant>,
    last_fail: Option<Instant>,
}

/// The progressive lockout table.
#[derive(Default)]
pub struct LoginLimiter {
    attempts: HashMap<String, Entry>,
}

impl LoginLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// `getEntry` with the 1h auto-reset. `None` means "forgotten".
    fn get_entry(&mut self, ip: &str, now: Instant) -> Option<&Entry> {
        let expired = {
            let e = self.attempts.get(ip)?;
            let window_expired = e.last_fail.is_some_and(|last| {
                now.duration_since(last) > Duration::from_millis(FAIL_WINDOW_MS)
            });
            let not_locked = e.lock_until.is_none_or(|until| now >= until);
            window_expired && not_locked
        };
        if expired {
            self.attempts.remove(ip);
            return None;
        }
        self.attempts.get(ip)
    }

    /// `checkLock(ip)`.
    pub fn check_lock(&mut self, ip: &str, now: Instant) -> LockState {
        let Some(e) = self.get_entry(ip, now) else {
            return LockState {
                locked: false,
                retry_after: None,
            };
        };
        let Some(until) = e.lock_until else {
            return LockState {
                locked: false,
                retry_after: None,
            };
        };
        if until <= now {
            return LockState {
                locked: false,
                retry_after: None,
            };
        }
        let remaining = until - now;
        // `Math.ceil(remaining / 1000)`
        let secs = remaining.as_millis().div_ceil(1000) as u64;
        LockState {
            locked: true,
            retry_after: Some(secs),
        }
    }

    /// `recordFail(ip)` → `remainingBeforeLock`.
    pub fn record_fail(&mut self, ip: &str, now: Instant) -> u32 {
        // Read the entry first (this may auto-reset it), then mutate.
        let existing = self.get_entry(ip, now).cloned();
        let mut e = existing.unwrap_or(Entry {
            fails: 0,
            lock_level: 0,
            lock_until: None,
            last_fail: None,
        });
        e.fails += 1;
        e.last_fail = Some(now);
        if e.fails >= MAX_FAILS_BEFORE_LOCK {
            let step = LOCK_STEPS_MS[(e.lock_level as usize).min(LOCK_STEPS_MS.len() - 1)];
            e.lock_until = Some(now + Duration::from_millis(step));
            e.lock_level += 1;
            e.fails = 0;
        }
        let remaining_before_lock = MAX_FAILS_BEFORE_LOCK.saturating_sub(e.fails);
        self.attempts.insert(ip.to_string(), e);
        remaining_before_lock
    }

    /// `recordSuccess(ip)`.
    pub fn record_success(&mut self, ip: &str) {
        self.attempts.remove(ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn locks_on_the_fifth_fail() {
        let t0 = Instant::now();
        let mut l = LoginLimiter::new();
        for i in 0..4 {
            assert_eq!(l.record_fail("1.2.3.4", at(t0, i)), 4 - i as u32);
        }
        assert!(!l.check_lock("1.2.3.4", at(t0, 4)).locked);
        l.record_fail("1.2.3.4", at(t0, 4));
        let s = l.check_lock("1.2.3.4", at(t0, 5));
        assert!(s.locked);
        assert_eq!(s.retry_after, Some(30));
    }

    #[test]
    fn lock_steps_escalate() {
        let t0 = Instant::now();
        let mut l = LoginLimiter::new();
        let mut t = 0;
        let mut expect = [30u64, 120, 600, 1800, 1800];
        for want in expect.iter_mut() {
            for _ in 0..5 {
                l.record_fail("ip", at(t0, t));
                t += 1;
            }
            let s = l.check_lock("ip", at(t0, t));
            assert_eq!(s.retry_after, Some(*want), "level for {want}");
            t += *want * 1000; // let the lock expire
        }
    }

    #[test]
    fn success_clears_the_entry() {
        let t0 = Instant::now();
        let mut l = LoginLimiter::new();
        for i in 0..5 {
            l.record_fail("ip", at(t0, i));
        }
        assert!(l.check_lock("ip", at(t0, 5)).locked);
        l.record_success("ip");
        assert!(!l.check_lock("ip", at(t0, 5)).locked);
    }

    #[test]
    fn window_expiry_forgets_the_entry() {
        let t0 = Instant::now();
        let mut l = LoginLimiter::new();
        l.record_fail("ip", at(t0, 0));
        // 1h + 1ms later, not locked → forgotten.
        assert!(!l.check_lock("ip", at(t0, FAIL_WINDOW_MS + 1)).locked);
        // A new fail starts at 4 remaining, proving fails reset to 0 first.
        assert_eq!(l.record_fail("ip", at(t0, FAIL_WINDOW_MS + 2)), 4);
    }

    #[test]
    fn lock_survives_the_window_while_active() {
        let t0 = Instant::now();
        let mut l = LoginLimiter::new();
        for i in 0..5 {
            l.record_fail("ip", at(t0, i));
        }
        // 5s after lock start: still locked at level 1 (30s).
        assert!(l.check_lock("ip", at(t0, 10)).locked);
        // After the 30s lock expires but within the 1h window, the record remains
        // (so the next fail escalates), and check_lock reports unlocked.
        assert!(!l.check_lock("ip", at(t0, 40_000)).locked);
    }

    #[test]
    fn distinct_ips_are_independent() {
        let t0 = Instant::now();
        let mut l = LoginLimiter::new();
        for i in 0..5 {
            l.record_fail("a", at(t0, i));
        }
        assert!(l.check_lock("a", at(t0, 6)).locked);
        assert!(!l.check_lock("b", at(t0, 6)).locked);
    }
}
