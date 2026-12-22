//! Coordinate-addressed, counter-based deterministic PRNG algebra (`SplitMix64` + `Philox4x32-10`)
//! and O(1) Vose Alias / Zipfian samplers.
//!
//! Guarantee: every cell `(master_seed, table_name, row_index, col_name, attempt)` maps to an
//! independent, high-quality random stream regardless of DataFusion thread count, partition
//! slicing, column projection pruning, `LIMIT`/`OFFSET`, or schema column additions.

#![forbid(unsafe_code)]

use std::f64::consts::TAU;

/// Stable 64-bit FNV-1a hash used for domain-separating table, column, and group names.
#[must_use]
pub const fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    hash
}

/// SplitMix64 bijective finalizer for seed domain separation.
#[must_use]
pub const fn mix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Combines two 64-bit seed coordinates into an uncorrelated 64-bit key.
#[must_use]
pub const fn combine_seed(a: u64, b: u64) -> u64 {
    mix64(a ^ mix64(b))
}

/// Derives a table-scoped seed from `(master_seed, table_name, spec_version)`.
#[must_use]
pub fn table_seed(master_seed: u64, table_name: &str, spec_version: u64) -> u64 {
    combine_seed(
        combine_seed(master_seed, fnv1a_64(table_name.as_bytes())),
        spec_version,
    )
}

/// Derives a row-scoped seed from `(table_seed, row_index)`.
#[must_use]
pub const fn row_seed(tbl_seed: u64, row_index: u64) -> u64 {
    combine_seed(tbl_seed, row_index)
}

/// Derives a column- or correlated-group-scoped seed from `(row_seed, name)`.
#[must_use]
pub fn named_seed(parent_seed: u64, name: &str) -> u64 {
    combine_seed(parent_seed, fnv1a_64(name.as_bytes()))
}

/// Derives a retry-attempt seed for bounded guard rejection sampling.
#[must_use]
pub const fn attempt_seed(col_seed: u64, attempt: u32) -> u64 {
    if attempt == 0 {
        col_seed
    } else {
        combine_seed(col_seed, (attempt as u64).wrapping_add(0x517C_C1B7_2722_0A95))
    }
}

/// Counter-based **Philox4x32-10** PRNG (Salmon et al., SC '11 — Random123).
///
/// Produces four uncorrelated `u32` words per 10-round Feistel-like block directly from
/// `(key, counter)`, enabling O(1) seek and zero cross-partition correlation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRng {
    key: [u32; 2],
    counter: [u32; 4],
    buffer: [u32; 4],
    buf_idx: usize,
}

impl CellRng {
    /// Creates a new counter-based `CellRng` from a 64-bit coordinate seed.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub const fn from_seed(seed: u64) -> Self {
        let mixed = mix64(seed);
        let k0 = mixed as u32;
        let k1 = (mixed >> 32) as u32;
        Self {
            key: [k0, k1],
            counter: [0, 0, 0, 0],
            buffer: [0; 4],
            buf_idx: 4,
        }
    }

    /// Creates a `CellRng` directly from `(master_seed, table_name, row_index, col_name, attempt)`.
    #[must_use]
    pub fn for_cell(
        master_seed: u64,
        table_name: &str,
        spec_version: u64,
        row_index: u64,
        col_name: &str,
        attempt: u32,
    ) -> Self {
        let ts = table_seed(master_seed, table_name, spec_version);
        let rs = row_seed(ts, row_index);
        let cs = named_seed(rs, col_name);
        Self::from_seed(attempt_seed(cs, attempt))
    }

    /// Splits off a deterministic child stream labeled by `tag`.
    #[must_use]
    pub fn fork(&mut self, tag: &str) -> Self {
        let s = combine_seed(self.next_u64(), fnv1a_64(tag.as_bytes()));
        Self::from_seed(s)
    }

    fn refill(&mut self) {
        const PHILOX_M0: u64 = 0xD251_1F53;
        const PHILOX_M1: u64 = 0xCD9E_8D57;
        const PHILOX_W0: u32 = 0x9E37_79B9;
        const PHILOX_W1: u32 = 0xBB67_AE85;

        let mut ctr = self.counter;
        let mut key = self.key;

        #[allow(clippy::cast_possible_truncation)]
        for _ in 0..10 {
            let p0 = PHILOX_M0.wrapping_mul(u64::from(ctr[0]));
            let p1 = PHILOX_M1.wrapping_mul(u64::from(ctr[2]));
            let hi0 = (p0 >> 32) as u32;
            let lo0 = p0 as u32;
            let hi1 = (p1 >> 32) as u32;
            let lo1 = p1 as u32;
            ctr = [hi1 ^ ctr[1] ^ key[0], lo1, hi0 ^ ctr[3] ^ key[1], lo0];
            key[0] = key[0].wrapping_add(PHILOX_W0);
            key[1] = key[1].wrapping_add(PHILOX_W1);
        }

        self.buffer = ctr;
        self.buf_idx = 0;

        // Increment 128-bit counter
        let (c0, carry0) = self.counter[0].overflowing_add(1);
        self.counter[0] = c0;
        if carry0 {
            let (c1, carry1) = self.counter[1].overflowing_add(1);
            self.counter[1] = c1;
            if carry1 {
                let (c2, carry2) = self.counter[2].overflowing_add(1);
                self.counter[2] = c2;
                if carry2 {
                    self.counter[3] = self.counter[3].wrapping_add(1);
                }
            }
        }
    }

    /// Returns the next uniform `u32`.
    pub fn next_u32(&mut self) -> u32 {
        if self.buf_idx >= 4 {
            self.refill();
        }
        let val = self.buffer[self.buf_idx];
        self.buf_idx += 1;
        val
    }

    /// Returns the next uniform `u64`.
    pub fn next_u64(&mut self) -> u64 {
        let lo = u64::from(self.next_u32());
        let hi = u64::from(self.next_u32());
        (hi << 32) | lo
    }

    /// Returns a uniform `f64` in `[0.0, 1.0)` with full 53-bit IEEE-754 mantissa precision.
    #[allow(clippy::cast_precision_loss)]
    pub fn next_f64_unit(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// Uniform `usize` in `[0, upper)` (unbiased Lemire/modulo reduction for small bounds).
    pub fn next_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        let bound = u64::try_from(upper).unwrap_or(u64::MAX);
        usize::try_from(self.next_u64_bound(bound)).unwrap_or(0)
    }

    /// Uniform `u64` in `[0, bound)` using rejection-free threshold reduction (unbiased).
    pub fn next_u64_bound(&mut self, bound: u64) -> u64 {
        if bound <= 1 {
            return 0;
        }
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let r = self.next_u64();
            if r >= threshold {
                return r % bound;
            }
        }
    }

    /// Uniform inclusive `i64` in `[min, max]`.
    pub fn next_i64_inclusive(&mut self, min: i64, max: i64) -> i64 {
        let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
        let span = hi.abs_diff(lo);
        if span == u64::MAX {
            return i64::from_ne_bytes(self.next_u64().to_ne_bytes());
        }
        let offset = self.next_u64_bound(span + 1);
        lo.wrapping_add_unsigned(offset)
    }

    /// Uniform `f64` in `[min, max]`.
    pub fn next_f64_range(&mut self, min: f64, max: f64) -> f64 {
        let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
        lo + self.next_f64_unit() * (hi - lo)
    }

    /// Gaussian sample via Box-Muller transform.
    pub fn next_normal(&mut self, mean: f64, stddev: f64) -> f64 {
        let u1 = self.next_f64_unit().max(1e-12);
        let u2 = self.next_f64_unit();
        let z0 = (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos();
        mean + z0 * stddev.abs()
    }

    /// Log-normal sample (`exp(Normal(mu, sigma))`).
    pub fn next_lognormal(&mut self, mu: f64, sigma: f64) -> f64 {
        self.next_normal(mu, sigma).exp()
    }

    /// Bernoulli trial returning `true` with probability `p ∈ [0.0, 1.0]`.
    pub fn next_bool_prob(&mut self, p: f64) -> bool {
        if p <= 0.0 {
            false
        } else if p >= 1.0 {
            true
        } else {
            self.next_f64_unit() < p
        }
    }

    /// Power-law Zipfian index in `[0, n)` with exponent `alpha > 0`.
    ///
    /// Uses fast continuous Pareto-Zipf inverse transform (O(1) time, O(1) memory, works for
    /// arbitrarily large parent tables like 10M+ rows without building a CDF array!).
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn next_zipf_index(&mut self, n: u64, alpha: f64) -> u64 {
        if n <= 1 {
            return 0;
        }
        let s = alpha.clamp(0.05, 5.0);
        let u = self.next_f64_unit().max(1e-12);
        let nf = n as f64;
        let idx = if (s - 1.0).abs() < 1e-4 {
            // s ≈ 1: harmonic inverse transform: (n + 1)^u - 1
            ((nf + 1.0).powf(u) - 1.0).floor()
        } else {
            let one_minus_s = 1.0 - s;
            let num = u * ((nf + 1.0).powf(one_minus_s) - 1.0) + 1.0;
            (num.powf(1.0 / one_minus_s) - 1.0).floor()
        };
        if !idx.is_finite() || idx < 0.0 {
            0
        } else {
            (idx as u64).min(n - 1)
        }
    }

    /// Deterministic RFC-4122 v4 UUID string.
    pub fn next_uuid_v4(&mut self) -> String {
        let hi = self.next_u64();
        let lo = self.next_u64();
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&hi.to_be_bytes());
        b[8..].copy_from_slice(&lo.to_be_bytes());
        b[6] = (b[6] & 0x0F) | 0x40;
        b[8] = (b[8] & 0x3F) | 0x80;
        format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
            b[14], b[15]
        )
    }
}

/// O(1) discrete weighted sampler constructed via **Vose's Alias Method**.
#[derive(Debug, Clone)]
pub struct VoseAliasTable {
    prob: Vec<f64>,
    alias: Vec<usize>,
}

impl VoseAliasTable {
    /// Builds an O(1) alias table from positive weights (falls back to uniform if sum <= 0).
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn from_weights(weights: &[f64]) -> Self {
        let n = weights.len();
        if n == 0 {
            return Self {
                prob: Vec::new(),
                alias: Vec::new(),
            };
        }
        let sum: f64 = weights.iter().copied().filter(|w| w.is_finite() && *w > 0.0).sum();
        if sum <= 0.0 {
            return Self {
                prob: vec![1.0; n],
                alias: (0..n).collect(),
            };
        }

        let nf = n as f64;
        let mut scaled: Vec<f64> = weights
            .iter()
            .map(|&w| if w.is_finite() && w > 0.0 { (w / sum) * nf } else { 0.0 })
            .collect();

        let mut small = Vec::with_capacity(n);
        let mut large = Vec::with_capacity(n);
        for (i, &p) in scaled.iter().enumerate() {
            if p < 1.0 {
                small.push(i);
            } else {
                large.push(i);
            }
        }

        let mut prob = vec![1.0; n];
        let mut alias = vec![0usize; n];

        while let (Some(l), Some(g)) = (small.pop(), large.pop()) {
            prob[l] = scaled[l];
            alias[l] = g;
            scaled[g] = (scaled[g] + scaled[l]) - 1.0;
            if scaled[g] < 1.0 {
                small.push(g);
            } else {
                large.push(g);
            }
        }
        for g in large {
            prob[g] = 1.0;
            alias[g] = g;
        }
        for l in small {
            prob[l] = 1.0;
            alias[l] = l;
        }

        Self { prob, alias }
    }

    /// Samples an index in `[0, len)` in O(1) time.
    #[must_use]
    pub fn sample(&self, rng: &mut CellRng) -> usize {
        let n = self.prob.len();
        if n <= 1 {
            return 0;
        }
        let col = rng.next_usize(n);
        if rng.next_f64_unit() < self.prob[col] {
            col
        } else {
            self.alias[col]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn philox_cell_rng_is_deterministic_and_coordinate_isolated() {
        let mut r1 = CellRng::for_cell(42, "trades", 1, 1000, "cusip", 0);
        let mut r2 = CellRng::for_cell(42, "trades", 1, 1000, "cusip", 0);
        let mut r_other_col = CellRng::for_cell(42, "trades", 1, 1000, "price", 0);
        let mut r_other_row = CellRng::for_cell(42, "trades", 1, 1001, "cusip", 0);
        let mut r_other_seed = CellRng::for_cell(43, "trades", 1, 1000, "cusip", 0);

        assert_eq!(r1.next_u64(), r2.next_u64());
        assert_eq!(r1.next_u64(), r2.next_u64());
        assert_ne!(r1.next_u64(), r_other_col.next_u64());
        assert_ne!(r1.next_u64(), r_other_row.next_u64());
        assert_ne!(r1.next_u64(), r_other_seed.next_u64());
    }

    #[test]
    fn vose_alias_respects_weights() {
        let tbl = VoseAliasTable::from_weights(&[80.0, 15.0, 5.0]);
        let mut rng = CellRng::from_seed(12345);
        let mut counts = [0u32; 3];
        for _ in 0..10_000 {
            counts[tbl.sample(&mut rng)] += 1;
        }
        assert!(counts[0] > 7600 && counts[0] < 8400, "counts={counts:?}");
        assert!(counts[1] > 1250 && counts[1] < 1750, "counts={counts:?}");
        assert!(counts[2] > 350 && counts[2] < 650, "counts={counts:?}");
    }

    #[test]
    fn zipf_favors_head_indices() {
        let mut rng = CellRng::from_seed(999);
        let mut top10 = 0u32;
        for _ in 0..5_000 {
            if rng.next_zipf_index(10_000, 1.3) < 10 {
                top10 += 1;
            }
        }
        assert!(top10 > 2000, "expected strong Zipf head skew, got {top10}/5000");
    }
}
