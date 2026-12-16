//! Cryptographic hashing (SHA-256, SRI, HMAC-SHA256) with Rayon parallel file hashing.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac as _};
use rayon::prelude::*;
use sha2::{Digest as _, Sha256};

type HmacSha256 = Hmac<Sha256>;

fn bytes_to_hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

pub fn sha256_hex(bytes: Vec<u8>) -> String {
    bytes_to_hex(&Sha256::digest(&bytes))
}

pub fn sri_sha256(bytes: Vec<u8>) -> String {
    let digest = Sha256::digest(&bytes);
    format!("sha256-{}", STANDARD.encode(digest))
}

pub fn base64_encode(text: String) -> String {
    STANDARD.encode(text.as_bytes())
}

pub fn hmac_sha256_hex(secret: String, message: String) -> Result<String, String> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|e| format!("invalid HMAC key: {e}"))?;
    mac.update(message.as_bytes());
    Ok(bytes_to_hex(&mac.finalize().into_bytes()))
}

pub fn hash_files_par(paths: Vec<String>) -> Result<Vec<(String, String)>, String> {
    paths
        .into_par_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).map_err(|e| format!("read `{path}`: {e}"))?;
            Ok((path, sha256_hex(bytes)))
        })
        .collect()
}
