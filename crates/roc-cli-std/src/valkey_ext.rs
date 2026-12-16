//! Opt-in Valkey / Redis [`ScriptExtension`] exposing BOTH `Valkey.*` and `Redis.*` (20 functions)
//! over RESP2/RESP3 under `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use redis::aio::MultiplexedConnection;
use redis::{Client, Value as RedisValue};
use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::runtime;

/// Opt-in Valkey & Redis scripting extension (`Valkey.*` and `Redis.*`).
#[derive(Clone, Default)]
pub struct ValkeyExtension {
    conns: Arc<Mutex<BTreeMap<u64, MultiplexedConnection>>>,
    next_id: Arc<AtomicU64>,
}

impl ValkeyExtension {
    pub fn new() -> Self {
        Self {
            conns: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl ScriptExtension for ValkeyExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("connect", "Connect to Valkey/Redis URL (e.g. redis://127.0.0.1:6379)"),
            ("close", "Close a Valkey/Redis connection handle"),
            ("ping", "Send PING and return response (typically \"PONG\")"),
            ("get", "GET a string key (returns Ok(val) or Ok(None) if absent)"),
            ("set", "SET key to value"),
            ("set_ex", "SET key to value with TTL in seconds"),
            ("del", "DELETE one or more keys, returning count deleted"),
            ("exists", "Check whether key exists"),
            ("ttl", "Return remaining TTL in seconds (-1 no expiry, -2 missing)"),
            ("expire", "Set expiry TTL in seconds on a key"),
            ("incr", "Atomically increment integer key by delta"),
            ("keys", "List keys matching pattern (e.g. \"session:*\")"),
            ("hget", "HGET field from a hash"),
            ("hset", "HSET field to value on a hash"),
            ("hgetall", "HGETALL returning a Record of all fields"),
            ("lpush", "LPUSH value onto a list, returning new length"),
            ("rpop", "RPOP value from a list"),
            ("lrange", "LRANGE start..stop returning List(Str)"),
            ("publish", "PUBLISH message to a Pub/Sub channel"),
            ("cmd", "Execute an arbitrary Valkey/Redis command (`[\"XADD\", \"s\", \"*\", \"k\", \"v\"]`)"),
        ];
        let mut functions = Vec::with_capacity(fn_defs.len() * 2);
        for module in ["Valkey", "Redis"] {
            for (f, doc) in fn_defs {
                functions.push(ExtensionFnMeta {
                    module: module.to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                });
            }
        }
        ExtensionMeta {
            name: "valkey".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Async Valkey & Redis scripting (strings, hashes, lists, streams, pub/sub, raw commands)"
                .to_owned(),
            modules: vec!["Valkey".to_owned(), "Redis".to_owned()],
            functions,
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        for module in ["Valkey", "Redis"] {
            self.register_for_module(reg, module);
        }
        Ok(())
    }
}

impl ValkeyExtension {
    fn register_for_module(&self, reg: &mut HostRegistry, module: &'static str) {
        let conns = Arc::clone(&self.conns);
        let seq = Arc::clone(&self.next_id);
        reg.register(module, "connect", move |_ctx, args| {
            let url = {
                let raw = arg_str(args, 0);
                if raw.is_empty() {
                    "redis://127.0.0.1:6379".to_owned()
                } else {
                    raw
                }
            };
            let res = runtime().block_on(async move {
                let client = Client::open(url.as_str())
                    .map_err(|e| format!("valkey open `{url}`: {e}"))?;
                client
                    .get_multiplexed_async_connection()
                    .await
                    .map_err(|e| format!("valkey connect `{url}`: {e}"))
            });
            match res {
                Ok(conn) => {
                    let id = seq.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut map) = conns.lock() {
                        map.insert(id, conn);
                    }
                    Ok(ScriptValue::ok(ScriptValue::U64(id)))
                }
                Err(msg) => Ok(ScriptValue::err(ScriptValue::str(msg))),
            }
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "close", move |_ctx, args| {
            let id = arg_u64(args, 0);
            if let Ok(mut map) = conns.lock() {
                map.remove(&id);
            }
            Ok(ScriptValue::ok(ScriptValue::Unit))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "ping", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(exec_cmd(&conns, id, "PING", &[])))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "get", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            Ok(res_to_sv(exec_cmd(&conns, id, "GET", &[key])))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "set", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            let val = arg_str(args, 2);
            Ok(res_to_sv(exec_cmd(&conns, id, "SET", &[key, val])))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "set_ex", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            let val = arg_str(args, 2);
            let ttl = arg_u64(args, 3).to_string();
            Ok(res_to_sv(exec_cmd(&conns, id, "SETEX", &[key, ttl, val])))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "del", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let keys = extract_str_or_list(args.get(1));
            Ok(res_to_sv(exec_cmd(&conns, id, "DEL", &keys)))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "exists", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            Ok(res_to_sv(
                exec_cmd(&conns, id, "EXISTS", &[key])
                    .map(|v| ScriptValue::Bool(matches!(v, ScriptValue::I64(n) if n > 0))),
            ))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "ttl", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            Ok(res_to_sv(exec_cmd(&conns, id, "TTL", &[key])))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "expire", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            let secs = arg_u64(args, 2).to_string();
            Ok(res_to_sv(
                exec_cmd(&conns, id, "EXPIRE", &[key, secs])
                    .map(|v| ScriptValue::Bool(matches!(v, ScriptValue::I64(n) if n > 0))),
            ))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "incr", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            let delta = if args.len() >= 3 {
                arg_i64(args, 2)
            } else {
                1
            };
            Ok(res_to_sv(exec_cmd(
                &conns,
                id,
                "INCRBY",
                &[key, delta.to_string()],
            )))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "keys", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let pat = {
                let raw = arg_str(args, 1);
                if raw.is_empty() { "*".to_owned() } else { raw }
            };
            Ok(res_to_sv(exec_cmd(&conns, id, "KEYS", &[pat])))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "hget", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(exec_cmd(
                &conns,
                id,
                "HGET",
                &[arg_str(args, 1), arg_str(args, 2)],
            )))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "hset", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(exec_cmd(
                &conns,
                id,
                "HSET",
                &[arg_str(args, 1), arg_str(args, 2), arg_str(args, 3)],
            )))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "hgetall", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let key = arg_str(args, 1);
            Ok(res_to_sv(exec_cmd(&conns, id, "HGETALL", &[key]).map(|v| {
                if let ScriptValue::List(items) = v {
                    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
                    let mut i = 0;
                    while i + 1 < items.len() {
                        let k = match &items[i] {
                            ScriptValue::Str(s) => s.to_string(),
                            other => other.to_string(),
                        };
                        map.insert(Arc::from(k), items[i + 1].clone());
                        i += 2;
                    }
                    ScriptValue::record(map)
                } else {
                    v
                }
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "lpush", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(exec_cmd(
                &conns,
                id,
                "LPUSH",
                &[arg_str(args, 1), arg_str(args, 2)],
            )))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "rpop", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(exec_cmd(
                &conns,
                id,
                "RPOP",
                &[arg_str(args, 1)],
            )))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "lrange", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(exec_cmd(
                &conns,
                id,
                "LRANGE",
                &[
                    arg_str(args, 1),
                    arg_i64(args, 2).to_string(),
                    arg_i64(args, 3).to_string(),
                ],
            )))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "publish", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(exec_cmd(
                &conns,
                id,
                "PUBLISH",
                &[arg_str(args, 1), arg_str(args, 2)],
            )))
        });

        let conns = Arc::clone(&self.conns);
        reg.register(module, "cmd", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let parts = extract_str_or_list(args.get(1));
            let Some((first, rest)) = parts.split_first() else {
                return Ok(ScriptValue::err(ScriptValue::str(
                    "Valkey.cmd! requires a non-empty command list",
                )));
            };
            Ok(res_to_sv(exec_cmd(&conns, id, first, rest)))
        });
    }
}

fn exec_cmd(
    conns: &Arc<Mutex<BTreeMap<u64, MultiplexedConnection>>>,
    id: u64,
    cmd_name: &str,
    cmd_args: &[String],
) -> Result<ScriptValue, String> {
    let mut conn = {
        let map = conns
            .lock()
            .map_err(|_| "valkey connection map poisoned".to_owned())?;
        map.get(&id)
            .cloned()
            .ok_or_else(|| format!("valkey handle `{id}` not found"))?
    };
    let mut cmd = redis::cmd(cmd_name);
    for a in cmd_args {
        cmd.arg(a);
    }
    runtime().block_on(async move {
        let val: RedisValue = cmd
            .query_async(&mut conn)
            .await
            .map_err(|e| format!("valkey `{cmd_name}`: {e}"))?;
        Ok(redis_val_to_sv(val))
    })
}

fn redis_val_to_sv(v: RedisValue) -> ScriptValue {
    match v {
        RedisValue::Nil => ScriptValue::none(),
        RedisValue::Int(n) => ScriptValue::I64(n),
        RedisValue::Double(f) => ScriptValue::F64(f),
        RedisValue::Boolean(b) => ScriptValue::Bool(b),
        RedisValue::SimpleString(s) | RedisValue::VerbatimString { text: s, .. } => {
            ScriptValue::str(s)
        }
        RedisValue::BulkString(bytes) => {
            ScriptValue::str(String::from_utf8_lossy(&bytes).into_owned())
        }
        RedisValue::Okay => ScriptValue::str("OK"),
        RedisValue::Array(items) | RedisValue::Set(items) => {
            ScriptValue::list(items.into_iter().map(redis_val_to_sv).collect())
        }
        RedisValue::Map(pairs) => {
            let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
            for (k, val) in pairs {
                let ks = match redis_val_to_sv(k) {
                    ScriptValue::Str(s) => s.to_string(),
                    other => other.to_string(),
                };
                map.insert(Arc::from(ks), redis_val_to_sv(val));
            }
            ScriptValue::record(map)
        }
        other => ScriptValue::str(format!("{other:?}")),
    }
}

fn res_to_sv(res: Result<ScriptValue, String>) -> ScriptValue {
    match res {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    match args.get(idx) {
        Some(ScriptValue::Str(s)) => s.to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn arg_u64(args: &[ScriptValue], idx: usize) -> u64 {
    match args.get(idx) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn arg_i64(args: &[ScriptValue], idx: usize) -> i64 {
    match args.get(idx) {
        Some(ScriptValue::I64(n)) => *n,
        Some(ScriptValue::U64(n)) => i64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn extract_str_or_list(val: Option<&ScriptValue>) -> Vec<String> {
    match val {
        Some(ScriptValue::List(items)) => items
            .iter()
            .map(|v| match v {
                ScriptValue::Str(s) => s.to_string(),
                other => other.to_string(),
            })
            .collect(),
        Some(ScriptValue::Str(s)) => vec![s.to_string()],
        Some(other) => vec![other.to_string()],
        None => Vec::new(),
    }
}
