//! Safe (`#![forbid(unsafe_code)]`) TCP wire-protocol probes for Postgres v3.0 Simple Query
//! and HTTP/2 gRPC (Arrow Flight SQL) preface handshakes.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs as _};
use std::time::Duration;

fn connect_with_timeout(host: &str, port: u16, timeout_secs: u64) -> Result<TcpStream, String> {
    let addr_str = format!("{host}:{port}");
    let addr: SocketAddr = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("resolve `{addr_str}`: {e}"))?
        .next()
        .ok_or_else(|| format!("no socket address resolved for `{addr_str}`"))?;
    let timeout = Duration::from_secs(timeout_secs.max(1));
    let stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("connect `{addr_str}`: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    Ok(stream)
}

fn read_pg_message(stream: &mut TcpStream) -> Result<(u8, Vec<u8>), String> {
    let mut hdr = [0u8; 5];
    stream
        .read_exact(&mut hdr)
        .map_err(|e| format!("pg_wire header read: {e}"))?;
    let tag = hdr[0];
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
    if len < 4 {
        return Err(format!("pg_wire invalid message length {len}"));
    }
    let body_len = usize::try_from(len - 4).map_err(|e| format!("pg_wire length overflow: {e}"))?;
    let mut body = vec![0u8; body_len];
    if body_len > 0 {
        stream
            .read_exact(&mut body)
            .map_err(|e| format!("pg_wire body read: {e}"))?;
    }
    Ok((tag, body))
}

/// Connects over `PostgreSQL` v3.0 wire protocol, completes Startup, runs a Simple Query (`'Q'`),
/// and returns the number of `'D'` (`DataRow`) messages received before `'Z'` (`ReadyForQuery`).
pub fn pg_wire_query(
    host: String,
    port: u16,
    user: String,
    database: String,
    sql: String,
) -> Result<u64, String> {
    let mut stream = connect_with_timeout(&host, port, 5)?;

    let mut params = Vec::new();
    params.extend_from_slice(b"user\0");
    params.extend_from_slice(user.as_bytes());
    params.push(0);
    params.extend_from_slice(b"database\0");
    params.extend_from_slice(database.as_bytes());
    params.extend_from_slice(b"\0\0");

    let startup_len = u32::try_from(8 + params.len()).map_err(|e| format!("startup too long: {e}"))?;
    let mut startup = Vec::with_capacity(8 + params.len());
    startup.extend_from_slice(&startup_len.to_be_bytes());
    startup.extend_from_slice(&196_608_u32.to_be_bytes()); // protocol 3.0
    startup.extend_from_slice(&params);
    stream
        .write_all(&startup)
        .map_err(|e| format!("pg_wire startup write: {e}"))?;

    loop {
        let (tag, body) = read_pg_message(&mut stream)?;
        if tag == b'E' {
            return Err(format!(
                "pg_wire startup error: {}",
                String::from_utf8_lossy(&body)
            ));
        }
        if tag == b'Z' {
            break;
        }
    }

    let mut sql_bytes = sql.into_bytes();
    sql_bytes.push(0);
    let query_len = u32::try_from(4 + sql_bytes.len()).map_err(|e| format!("query too long: {e}"))?;
    let mut query_frame = Vec::with_capacity(5 + sql_bytes.len());
    query_frame.push(b'Q');
    query_frame.extend_from_slice(&query_len.to_be_bytes());
    query_frame.extend_from_slice(&sql_bytes);
    stream
        .write_all(&query_frame)
        .map_err(|e| format!("pg_wire query write: {e}"))?;

    let mut rows: u64 = 0;
    loop {
        let (tag, body) = read_pg_message(&mut stream)?;
        match tag {
            b'D' => rows = rows.saturating_add(1),
            b'E' => {
                return Err(format!(
                    "pg_wire query error: {}",
                    String::from_utf8_lossy(&body)
                ));
            }
            b'Z' => break,
            _ => {}
        }
    }
    Ok(rows)
}

/// Sends an HTTP/2 client connection preface (`PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`) to a gRPC /
/// Arrow Flight SQL endpoint and returns the number of response frame bytes received.
pub fn http2_preface_probe(host: String, port: u16) -> Result<u64, String> {
    let mut stream = connect_with_timeout(&host, port, 5)?;
    stream
        .write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
        .map_err(|e| format!("http2 preface write: {e}"))?;
    let mut buf = [0u8; 64];
    let n = stream
        .read(&mut buf)
        .map_err(|e| format!("http2 preface read: {e}"))?;
    if n == 0 {
        return Err(format!(
            "empty response to HTTP/2 preface from {host}:{port}"
        ));
    }
    Ok(n as u64)
}
