//! Zero-cost, `#![forbid(unsafe_code)]`, `wasm32`-compatible observability substrate for
//! `roc-forge` procedures, parallel evaluations, and distributed DAG flows.
//!
//! All hot paths gate on a single relaxed `AtomicU64` bitmask (`FlowObserver::active_mask()`),
//! incurring `< 1 ns` and zero allocations when no `OTel` tracer, flight recorder, or USDT/eBPF
//! probe is attached.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Fast-path Probe Bitmask Flags (single relaxed atomic check < 1 ns)
// ---------------------------------------------------------------------------

pub const PROBE_NONE: u64 = 0;
pub const PROBE_FLOW_RUN: u64 = 1 << 0;
pub const PROBE_FLOW_WAVE: u64 = 1 << 1;
pub const PROBE_FLOW_STEP: u64 = 1 << 2;
pub const PROBE_FLOW_CUSTOM: u64 = 1 << 3;
pub const PROBE_EVAL_FN: u64 = 1 << 4;
pub const PROBE_EVAL_PAR: u64 = 1 << 5;
pub const PROBE_EVAL_ROP: u64 = 1 << 6;
pub const PROBE_COMPUTE_THROTTLE: u64 = 1 << 7;
pub const PROBE_COMPUTE_FLIGHT: u64 = 1 << 8;
pub const PROBE_COMPUTE_WASM: u64 = 1 << 9;
pub const PROBE_DQ_MEDIA: u64 = 1 << 10;
pub const PROBE_ASYNC_POLL: u64 = 1 << 11;
pub const PROBE_PROC: u64 = 1 << 12;
pub const PROBE_ORCH_EVENT: u64 = 1 << 13;
pub const PROBE_ORCH_BARRIER: u64 = 1 << 14;
pub const PROBE_ORCH_WATCHDOG: u64 = 1 << 15;
pub const PROBE_SQL_EXEC: u64 = 1 << 16;
pub const PROBE_UDF_BATCH: u64 = 1 << 17;
pub const PROBE_STREAM_WINDOW: u64 = 1 << 18;
pub const PROBE_PROJ_ROUTE: u64 = 1 << 19;
pub const PROBE_PROJ_RACE: u64 = 1 << 20;
pub const PROBE_PROJ_CACHE: u64 = 1 << 21;
pub const PROBE_PROJ_MAT: u64 = 1 << 22;
pub const PROBE_RESOURCE_PRESSURE: u64 = 1 << 23;
pub const PROBE_ALL: u64 = (1 << 24) - 1;

static SPAN_SEQ: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);

/// Deterministic, dependency-free, `wasm32`-safe non-zero 64-bit ID generator (`SplitMix64`).
#[must_use]
pub fn next_nonzero_u64() -> u64 {
    let seq = SPAN_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut z = seq.wrapping_add(now_unix_ns_approx()).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let out = z ^ (z >> 31);
    if out == 0 { 1 } else { out }
}

/// Stable FNV-1a 64-bit hash for interning symbol/flow/node names into eBPF integer maps.
#[must_use]
pub fn hash_symbol_u64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Current wall-clock timestamp in Unix nanoseconds (returns `0` on `wasm32` without host clock).
#[must_use]
pub fn now_unix_ns_approx() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

mod hex_u128 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &u128, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("{v:032x}"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
        let raw = String::deserialize(d)?;
        u128::from_str_radix(raw.trim(), 16).map_err(serde::de::Error::custom)
    }
}

mod hex_u64 {
    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("{v:016x}"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let raw = String::deserialize(d)?;
        u64::from_str_radix(raw.trim(), 16).map_err(serde::de::Error::custom)
    }
}

mod opt_hex_u64 {
    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(clippy::ref_option)]
    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(id) => s.serialize_some(&format!("{id:016x}")),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        let opt = Option::<String>::deserialize(d)?;
        match opt {
            Some(raw) => u64::from_str_radix(raw.trim(), 16)
                .map(Some)
                .map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

/// W3C Trace Context (`traceparent` v00) carried across Roc threads, Arrow Flight gRPC calls,
/// durable `PullQueue` records, and 64-bit USDT/eBPF registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct W3cTraceContext {
    /// 128-bit W3C Trace ID (guaranteed non-zero; serialized as 32-char lowercase hex).
    #[serde(with = "hex_u128")]
    pub trace_id: u128,
    /// 64-bit W3C Span ID (guaranteed non-zero; serialized as 16-char lowercase hex).
    #[serde(with = "hex_u64")]
    pub span_id: u64,
    /// Optional parent 64-bit Span ID for parent-child hierarchy reconstruction.
    #[serde(default, with = "opt_hex_u64")]
    pub parent_span_id: Option<u64>,
    /// W3C trace flags (`0x01` = sampled).
    pub trace_flags: u8,
}

impl Default for W3cTraceContext {
    fn default() -> Self {
        Self::new_root(true)
    }
}

impl W3cTraceContext {
    /// Creates a new root trace context with fresh 128-bit `trace_id` and 64-bit `span_id`.
    #[must_use]
    pub fn new_root(sampled: bool) -> Self {
        let hi = next_nonzero_u64();
        let lo = next_nonzero_u64();
        let trace_id = (u128::from(hi) << 64) | u128::from(lo);
        Self {
            trace_id: if trace_id == 0 { 1 } else { trace_id },
            span_id: next_nonzero_u64(),
            parent_span_id: None,
            trace_flags: u8::from(sampled),
        }
    }

    /// Creates a child span inheriting the same `trace_id` and `trace_flags`.
    #[must_use]
    pub fn child(&self) -> Self {
        Self {
            trace_id: self.trace_id,
            span_id: next_nonzero_u64(),
            parent_span_id: Some(self.span_id),
            trace_flags: self.trace_flags,
        }
    }

    /// Splits the 128-bit W3C `trace_id` into `(high_64, low_64)` for 64-bit USDT/eBPF registers.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub const fn trace_id_hi_lo(&self) -> (u64, u64) {
        ((self.trace_id >> 64) as u64, self.trace_id as u64)
    }

    /// Returns the 32-character lowercase hex W3C `trace-id`.
    #[must_use]
    pub fn trace_id_hex(&self) -> String {
        format!("{:032x}", self.trace_id)
    }

    /// Returns the 16-character lowercase hex W3C `span-id`.
    #[must_use]
    pub fn span_id_hex(&self) -> String {
        format!("{:016x}", self.span_id)
    }

    /// Returns the optional 16-character lowercase hex parent `span-id`.
    #[must_use]
    pub fn parent_span_id_hex(&self) -> Option<String> {
        self.parent_span_id.map(|id| format!("{id:016x}"))
    }

    /// Returns `true` if the W3C sampled flag (`0x01`) is set.
    #[must_use]
    pub const fn is_sampled(&self) -> bool {
        (self.trace_flags & 0x01) != 0
    }

    /// Serializes as a canonical W3C `traceparent` header (`00-<trace_id>-<span_id>-<flags>`).
    #[must_use]
    pub fn to_traceparent(&self) -> String {
        format!(
            "00-{:032x}-{:016x}-{:02x}",
            self.trace_id, self.span_id, self.trace_flags
        )
    }

    /// Parses a W3C `traceparent` header (`00-<32hex>-<16hex>-<2hex>`), rejecting all-zero IDs.
    #[must_use]
    pub fn parse_traceparent(raw: &str) -> Option<Self> {
        let parts: Vec<&str> = raw.trim().split('-').collect();
        if parts.len() != 4 || parts[0] != "00" {
            return None;
        }
        if parts[1].len() != 32 || parts[2].len() != 16 || parts[3].len() != 2 {
            return None;
        }
        let trace_id = u128::from_str_radix(parts[1], 16).ok()?;
        let span_id = u64::from_str_radix(parts[2], 16).ok()?;
        let trace_flags = u8::from_str_radix(parts[3], 16).ok()?;
        if trace_id == 0 || span_id == 0 {
            return None;
        }
        Some(Self {
            trace_id,
            span_id,
            parent_span_id: None,
            trace_flags,
        })
    }

    /// Parses either a full W3C `traceparent` or a bare 32-char hex `trace-id`.
    #[must_use]
    pub fn from_trace_id_or_parent(raw: &str) -> Option<Self> {
        if let Some(ctx) = Self::parse_traceparent(raw) {
            return Some(ctx);
        }
        let trimmed = raw.trim();
        if trimmed.len() == 32
            && let Ok(tid) = u128::from_str_radix(trimmed, 16)
            && tid != 0
        {
            return Some(Self {
                trace_id: tid,
                span_id: next_nonzero_u64(),
                parent_span_id: None,
                trace_flags: 0x01,
            });
        }
        None
    }
}

/// Cross-span causal reference (used by `Flow.join` fan-in & Saga compensation rollbacks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanLink {
    #[serde(with = "hex_u128")]
    pub trace_id: u128,
    #[serde(with = "hex_u64")]
    pub span_id: u64,
    pub kind: String,
}

/// Railway-Oriented Programming execution track for a probe event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeTrack {
    #[default]
    Ok,
    Err,
    Paused,
    Compensating,
    Recovered,
}

impl ProbeTrack {
    /// Compact 1-byte code for USDT/eBPF scalar register arguments.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Err => 1,
            Self::Paused => 2,
            Self::Compensating => 3,
            Self::Recovered => 4,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Err => "err",
            Self::Paused => "paused",
            Self::Compensating => "compensating",
            Self::Recovered => "recovered",
        }
    }
}

/// Lifecycle phase of a probe event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbePhase {
    Start,
    End,
    #[default]
    Point,
}

/// Zero-Raw-Data safe structured telemetry event emitted to `OTel`, USDT/eBPF, and `FlightRecorder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeEvent {
    pub timestamp_unix_ns: u64,
    pub provider: String,
    pub probe: String,
    pub phase: ProbePhase,
    pub trace: W3cTraceContext,
    pub name: String,
    pub wave_idx: Option<u32>,
    pub attempt: Option<u32>,
    pub track: ProbeTrack,
    pub duration_ns: u64,
    pub fuel_consumed: u64,
    pub bytes_processed: u64,
    pub worker_id: Option<String>,
    pub attributes: BTreeMap<String, String>,
    pub links: Vec<SpanLink>,
}

impl ProbeEvent {
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        probe: impl Into<String>,
        phase: ProbePhase,
        trace: W3cTraceContext,
        name: impl Into<String>,
    ) -> Self {
        Self {
            timestamp_unix_ns: now_unix_ns_approx(),
            provider: provider.into(),
            probe: probe.into(),
            phase,
            trace,
            name: name.into(),
            wave_idx: None,
            attempt: None,
            track: ProbeTrack::Ok,
            duration_ns: 0,
            fuel_consumed: 0,
            bytes_processed: 0,
            worker_id: None,
            attributes: BTreeMap::new(),
            links: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_wave(mut self, wave: u32) -> Self {
        self.wave_idx = Some(wave);
        self
    }

    #[must_use]
    pub fn with_attempt(mut self, attempt: u32) -> Self {
        self.attempt = Some(attempt);
        self
    }

    #[must_use]
    pub fn with_track(mut self, track: ProbeTrack) -> Self {
        self.track = track;
        self
    }

    #[must_use]
    pub fn with_duration_ns(mut self, duration_ns: u64) -> Self {
        self.duration_ns = duration_ns;
        self
    }

    #[must_use]
    pub fn with_fuel(mut self, fuel: u64) -> Self {
        self.fuel_consumed = fuel;
        self
    }

    #[must_use]
    pub fn with_bytes(mut self, bytes: u64) -> Self {
        self.bytes_processed = bytes;
        self
    }

    #[must_use]
    pub fn with_worker(mut self, worker_id: impl Into<String>) -> Self {
        self.worker_id = Some(worker_id.into());
        self
    }

    #[must_use]
    pub fn with_attr(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.attributes.insert(k.into(), v.into());
        self
    }

    #[must_use]
    pub fn with_attrs(mut self, attrs: BTreeMap<String, String>) -> Self {
        self.attributes.extend(attrs);
        self
    }

    #[must_use]
    pub fn with_links(mut self, links: Vec<SpanLink>) -> Self {
        self.links = links;
        self
    }
}

/// Safe, pluggable observability sink injected into `ScriptContext`, `Evaluator`, `portico-compute`,
/// and `dq-unstructured`.
///
/// Implementors MUST keep `active_mask()` to a single relaxed atomic load (`< 1 ns`) so unattached
/// probe sites pay near-zero overhead.
pub trait FlowObserver: Send + Sync {
    /// Bitmask of currently enabled probe categories (`PROBE_*`).
    fn active_mask(&self) -> u64;

    /// Emits a structured probe event to downstream sinks (`OTel`, USDT/eBPF, `FlightRecorder`).
    fn emit(&self, event: ProbeEvent);

    /// Returns `true` if a lazy declarative `Flow.probe(name, extractor_fn)` should evaluate its
    /// pure extractor closure. Returning `false` skips Roc evaluation entirely!
    fn should_eval_custom_probe(&self, _probe_name: &str) -> bool {
        (self.active_mask() & PROBE_FLOW_CUSTOM) != 0
    }

    /// Returns `true` if pure Roc function entry/exit tracing should fire for `fn_name`.
    fn should_trace_fn(&self, _fn_name: &str) -> bool {
        (self.active_mask() & PROBE_EVAL_FN) != 0
    }
}

/// Zero-overhead default observer (always disabled).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopObserver;

impl FlowObserver for NoopObserver {
    #[inline]
    fn active_mask(&self) -> u64 {
        PROBE_NONE
    }

    #[inline]
    fn emit(&self, _event: ProbeEvent) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w3c_traceparent_roundtrip_and_register_split() {
        let root = W3cTraceContext::new_root(true);
        let tp = root.to_traceparent();
        let parsed = W3cTraceContext::parse_traceparent(&tp).expect("valid traceparent");
        assert_eq!(parsed.trace_id, root.trace_id);
        assert_eq!(parsed.span_id, root.span_id);
        assert!(parsed.is_sampled());

        let (hi, lo) = root.trace_id_hi_lo();
        assert_eq!((u128::from(hi) << 64) | u128::from(lo), root.trace_id);

        let child = root.child();
        assert_eq!(child.trace_id, root.trace_id);
        assert_eq!(child.parent_span_id, Some(root.span_id));
        assert_ne!(child.span_id, root.span_id);

        // Rejects all-zero W3C traceparent
        assert!(
            W3cTraceContext::parse_traceparent(
                "00-00000000000000000000000000000000-0000000000000001-01"
            )
            .is_none()
        );
    }
}
