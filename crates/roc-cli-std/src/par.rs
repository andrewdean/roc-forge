//! Rayon parallel combinators accepting compiled Roc closures directly!
//!
//! Because Roc code transpiled via `roc-js --emit=rs` compiles into ordinary Rust functions
//! and closures, Rayon can execute arbitrary user-defined Roc logic across CPU cores with
//! zero C-ABI trampoline and zero wire serialization.

use rayon::prelude::*;

/// Map a compiled Roc closure across a `List(a)` in parallel on Rayon's work-stealing pool.
pub fn map<T, U, F>(items: Vec<T>, f: F) -> Vec<U>
where
    T: Send,
    U: Send,
    F: Fn(T) -> U + Sync + Send,
{
    items.into_par_iter().map(f).collect()
}

/// Fallible parallel map over `List(a)` using a compiled Roc closure returning `Try(b, err)`.
pub fn try_map<T, U, E, F>(items: Vec<T>, f: F) -> Result<Vec<U>, E>
where
    T: Send,
    U: Send,
    E: Send,
    F: Fn(T) -> Result<U, E> + Sync + Send,
{
    items.into_par_iter().map(f).collect()
}

/// Parallel filter over `List(a)` using a compiled Roc predicate.
pub fn keep_if<T, F>(items: Vec<T>, pred: F) -> Vec<T>
where
    T: Send + Clone,
    F: Fn(T) -> bool + Sync + Send,
{
    items
        .into_par_iter()
        .filter(|item| pred(item.clone()))
        .collect()
}

/// Current Rayon worker thread count.
pub fn thread_count(_unit: ()) -> u64 {
    rayon::current_num_threads() as u64
}
