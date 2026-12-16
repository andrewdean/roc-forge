//! WebSocket session benchmark & probe powered by `tokio-tungstenite`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::Message;

use crate::bench::{BenchStats, summarize_latencies};
use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeResult {
    pub completed: bool,
    pub binary_frames: u32,
    pub binary_bytes: u64,
    pub seen_tags: Vec<u8>,
    pub text_messages: Vec<String>,
    pub duration_ms: u64,
}

/// Connects to a WebSocket endpoint, waits for `wait_ready_text` + `required_initial_binary_tags`,
/// sends an optional `send_text` frame, and waits for matching `expect_reply_text` +
/// `expect_reply_binary_tag` (`0xFF` = none).
pub fn exchange(
    url: String,
    wait_ready_text: String,
    required_initial_binary_tags: Vec<u8>,
    send_text: String,
    expect_reply_text: String,
    expect_reply_binary_tag: u8,
    timeout_ms: u64,
) -> Result<ExchangeResult, String> {
    let timeout_ms = timeout_ms.max(500);
    runtime().block_on(async move {
        let started = Instant::now();
        let fut = async move {
            let (mut ws, _) = tokio_tungstenite::connect_async(&url)
                .await
                .map_err(|e| format!("WS_CONNECT {url}: {e}"))?;

            let mut seen_tags: Vec<u8> = Vec::new();
            let mut text_messages: Vec<String> = Vec::new();
            let mut binary_frames: u32 = 0;
            let mut binary_bytes: u64 = 0;
            let mut ready_seen = wait_ready_text.is_empty();
            let mut sent_outbound = send_text.is_empty();
            let mut reply_text_seen = expect_reply_text.is_empty();
            let mut reply_tag_seen = expect_reply_binary_tag == 0xFF;

            let init_done = |ready: bool, tags: &[u8]| -> bool {
                ready && required_initial_binary_tags.iter().all(|t| tags.contains(t))
            };

            if !sent_outbound && init_done(ready_seen, &seen_tags) {
                ws.send(Message::Text(send_text.clone().into()))
                    .await
                    .map_err(|e| format!("WS_SEND: {e}"))?;
                sent_outbound = true;
            }

            while !(sent_outbound
                && reply_text_seen
                && reply_tag_seen
                && init_done(ready_seen, &seen_tags))
            {
                match ws.next().await {
                    Some(Ok(Message::Text(txt))) => {
                        let s = txt.to_string();
                        if !ready_seen && s.contains(&wait_ready_text) {
                            ready_seen = true;
                        }
                        if sent_outbound && !reply_text_seen && s.contains(&expect_reply_text) {
                            reply_text_seen = true;
                        }
                        text_messages.push(s);
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        binary_frames = binary_frames.saturating_add(1);
                        binary_bytes =
                            binary_bytes.saturating_add(u64::try_from(bin.len()).unwrap_or(0));
                        if let Some(&tag) = bin.first() {
                            if !seen_tags.contains(&tag) {
                                seen_tags.push(tag);
                            }
                            if sent_outbound && !reply_tag_seen && tag == expect_reply_binary_tag {
                                reply_tag_seen = true;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = ws.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(format!("WS_RECV: {e}")),
                }

                if !sent_outbound && init_done(ready_seen, &seen_tags) {
                    ws.send(Message::Text(send_text.clone().into()))
                        .await
                        .map_err(|e| format!("WS_SEND: {e}"))?;
                    sent_outbound = true;
                }
            }

            let _ = ws.close(None).await;
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

            Ok(ExchangeResult {
                completed: sent_outbound
                    && reply_text_seen
                    && reply_tag_seen
                    && init_done(ready_seen, &seen_tags),
                binary_frames,
                binary_bytes,
                seen_tags,
                text_messages,
                duration_ms,
            })
        };

        tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
            .await
            .unwrap_or_else(|_| Err(format!("WS_TIMEOUT after {timeout_ms}ms")))
    })
}

pub fn bench_ws_sessions(
    url: String,
    request_json: String,
    concurrency: u64,
    iterations: u64,
) -> Result<BenchStats, String> {
    let workers = usize::try_from(concurrency.max(1)).unwrap_or(1);
    let url = Arc::new(url);
    let req_msg = Arc::new(request_json);
    let next_idx = Arc::new(AtomicU64::new(0));

    let (lats, total_bytes, errs, elapsed) = runtime().block_on(async move {
        let t0 = Instant::now();
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let url = Arc::clone(&url);
            let req_msg = Arc::clone(&req_msg);
            let next_idx = Arc::clone(&next_idx);
            handles.push(tokio::spawn(async move {
                let mut lats = Vec::new();
                let mut bytes: u64 = 0;
                let mut errs = Vec::new();
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= iterations {
                        break;
                    }
                    let req_t0 = Instant::now();
                    let session_res = tokio::time::timeout(Duration::from_secs(10), async {
                        let (mut ws, _) = tokio_tungstenite::connect_async(url.as_str())
                            .await
                            .map_err(|e| format!("ws connect: {e}"))?;
                        if !req_msg.is_empty() {
                            ws.send(Message::Text((*req_msg).clone().into()))
                                .await
                                .map_err(|e| format!("ws send: {e}"))?;
                        }
                        let mut rx_bytes: u64 = 0;
                        while let Some(msg) = ws.next().await {
                            match msg {
                                Ok(Message::Binary(b)) => {
                                    rx_bytes += b.len() as u64;
                                    break;
                                }
                                Ok(Message::Text(t)) => {
                                    rx_bytes += t.len() as u64;
                                    break;
                                }
                                Ok(Message::Close(_)) => break,
                                Ok(_) => {}
                                Err(e) => return Err(format!("ws recv: {e}")),
                            }
                        }
                        let _ = ws.close(None).await;
                        Ok::<u64, String>(rx_bytes)
                    })
                    .await;
                    match session_res {
                        Ok(Ok(rx)) => {
                            bytes += rx;
                            lats.push(u64::try_from(req_t0.elapsed().as_micros()).unwrap_or(0));
                        }
                        Ok(Err(e)) => {
                            if errs.len() < 8 {
                                errs.push(e);
                            }
                        }
                        Err(_) => {
                            if errs.len() < 8 {
                                errs.push("ws session timeout".into());
                            }
                        }
                    }
                }
                (lats, bytes, errs)
            }));
        }

        let mut all_lats = Vec::new();
        let mut sum_bytes: u64 = 0;
        let mut all_errs = Vec::new();
        for h in handles {
            if let Ok((l, b, e)) = h.await {
                all_lats.extend(l);
                sum_bytes += b;
                if all_errs.len() < 16 {
                    all_errs.extend(e);
                }
            }
        }
        (all_lats, sum_bytes, all_errs, t0.elapsed())
    });

    Ok(summarize_latencies(iterations, lats, total_bytes, errs, elapsed))
}
