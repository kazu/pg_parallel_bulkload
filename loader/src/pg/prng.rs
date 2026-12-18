//! PostgreSQL's pseudo-random number generator (`pg_prng`, xoroshiro128**),
//! seeded so that a sample is reproducible.

use pgrx::pg_sys;

pub struct Prng(pg_sys::pg_prng_state);

impl Prng {
    /// `pg_prng_seed(seed)`.
    pub fn seeded(seed: u64) -> Prng {
        let mut state = pg_sys::pg_prng_state { s0: 0, s1: 0 };
        // SAFETY: a state on the stack, seeded before use.
        unsafe { pg_sys::pg_prng_seed(&mut state, seed) };
        Prng(state)
    }

    /// A number in `0..n` (`pg_prng_uint64_range(0, n - 1)`); `n` > 0.
    pub fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0, "an empty range");
        // SAFETY: a seeded state.
        unsafe { pg_sys::pg_prng_uint64_range(&mut self.0, 0, n - 1) }
    }
}
