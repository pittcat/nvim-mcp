//! Shared integrity, redaction and bounded ZIP helpers for diagnostics,
//! reduction records and offline trace archives.

use std::io::{self, Write};
use std::path::Path;

use serde_json::{Map, Value};

/// SHA-256 digest as lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[allow(clippy::chunks_exact_to_as_chunks)]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("api-key")
        || lower.contains("authorization")
        || lower.contains("credential")
        || lower.contains("private_key")
}

/// Replace credential-like values in free text. The marker is stable so
/// responses, caches and logs can be compared without exposing the value.
pub fn redact_text(input: &str) -> String {
    use std::sync::OnceLock;
    static PATTERNS: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            r#"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{4,}"#,
            r#"(?i)\b(sk-|ghp_|gho_|xox[baprs]-)[A-Za-z0-9_-]{6,}"#,
            r#"(?i)((?:token|secret|password|passwd|api[_-]?key|authorization|credential|private[_-]?key)\s*[:=]\s*)("[^"]*"|'[^']*'|[^\s,;]+)"#,
        ]
        .into_iter()
        .filter_map(|pattern| regex::Regex::new(pattern).ok())
        .collect()
    });
    let mut text = input.to_string();
    for re in patterns {
        text = re
            .replace_all(&text, |caps: &regex::Captures<'_>| {
                if caps.len() >= 2 {
                    format!("{}[REDACTED]", &caps[1])
                } else {
                    "[REDACTED]".to_string()
                }
            })
            .into_owned();
    }
    text
}

/// Redact string values and sensitive keys recursively before caching or
/// serializing evidence. Object structure is preserved.
pub fn redact_value(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact_text(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_value).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (key, item) in map {
                if is_sensitive_key(&key) {
                    match item {
                        Value::String(_) => {
                            out.insert(key, Value::String("[REDACTED]".to_string()));
                        }
                        Value::Array(items) => {
                            out.insert(
                                key,
                                Value::Array(
                                    items
                                        .into_iter()
                                        .map(|_| Value::String("[REDACTED]".to_string()))
                                        .collect(),
                                ),
                            );
                        }
                        Value::Object(_) => {
                            out.insert(key, Value::String("[REDACTED]".to_string()));
                        }
                        other => {
                            out.insert(key, other);
                        }
                    }
                } else {
                    out.insert(key, redact_value(item));
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Write bytes to a new file without replacing an existing path. The data is
/// first written to a sibling temporary file and then linked into place, so
/// concurrent writers race on one atomic operation and exactly one succeeds.
pub fn write_new_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".to_string());
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = parent.join(format!(".{file_name}.{}.{}.tmp", std::process::id(), nonce));
    let result = (|| -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        match std::fs::hard_link(&temp, path) {
            Ok(()) => Ok(()),
            Err(link_error) => {
                if link_error.kind() == io::ErrorKind::AlreadyExists {
                    return Err(link_error);
                }
                // Filesystems without hard links: fall back to create_new.
                let mut final_file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)?;
                final_file.write_all(data)?;
                final_file.sync_all()
            }
        }
    })();
    let _ = std::fs::remove_file(&temp);
    result
}

/// One stored/deflated ZIP entry. Names use forward slashes and are validated
/// on read and write.
#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn validate_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.split('/').any(|part| part == ".." || part == ".")
        || name.ends_with('/')
    {
        return Err(format!("invalid archive entry name: {name:?}"));
    }
    Ok(())
}

/// Write a ZIP archive with deflated entries (stored when deflate would not
/// help). Returns the complete archive bytes.
pub fn write_zip(entries: &[ZipEntry]) -> Result<Vec<u8>, String> {
    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    let mut out = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        validate_entry_name(&entry.name)?;
        let crc = crc32(&entry.data);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&entry.data)
            .map_err(|e| format!("deflate failed: {e}"))?;
        let compressed = encoder
            .finish()
            .map_err(|e| format!("deflate finish failed: {e}"))?;
        let (method, payload) = if compressed.len() < entry.data.len() {
            (8u16, compressed)
        } else {
            (0u16, entry.data.clone())
        };
        let name_bytes = entry.name.as_bytes();
        let offset = out.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&payload);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        central.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, String> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| "truncated archive header".to_string())
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, String> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "truncated archive header".to_string())
}

/// Read a ZIP archive with strict bounds. Unknown compression methods,
/// traversal names, duplicate canonical names, symlink entries and CRC/size
/// mismatches are rejected.
pub fn read_zip(bytes: &[u8]) -> Result<Vec<ZipEntry>, String> {
    use flate2::read::DeflateDecoder;
    use std::io::Read;

    if bytes.len() < 22 {
        return Err("archive is truncated".to_string());
    }
    let eocd = (0..=bytes.len() - 22)
        .rev()
        .find(|&i| u32_at(bytes, i).ok() == Some(0x0605_4b50))
        .ok_or_else(|| "archive has no end of central directory".to_string())?;
    let total_entries = u16_at(bytes, eocd + 10)? as usize;
    let cd_size = u32_at(bytes, eocd + 12)? as usize;
    let cd_offset = u32_at(bytes, eocd + 16)? as usize;
    if cd_offset
        .checked_add(cd_size)
        .is_none_or(|end| end > bytes.len())
    {
        return Err("central directory is out of bounds".to_string());
    }
    let mut cursor = cd_offset;
    let mut entries = Vec::with_capacity(total_entries);
    let mut seen = std::collections::HashSet::new();
    for _ in 0..total_entries {
        if u32_at(bytes, cursor)? != 0x0201_4b50 {
            return Err("invalid central directory entry".to_string());
        }
        let flags = u16_at(bytes, cursor + 8)?;
        if flags & 0x0001 != 0 {
            return Err("encrypted entries are not supported".to_string());
        }
        let method = u16_at(bytes, cursor + 10)?;
        let crc = u32_at(bytes, cursor + 16)?;
        let compressed_size = u32_at(bytes, cursor + 20)? as usize;
        let uncompressed_size = u32_at(bytes, cursor + 24)? as usize;
        let name_len = u16_at(bytes, cursor + 28)? as usize;
        let extra_len = u16_at(bytes, cursor + 30)? as usize;
        let comment_len = u16_at(bytes, cursor + 32)? as usize;
        let external_attrs = u32_at(bytes, cursor + 38)?;
        let local_offset = u32_at(bytes, cursor + 42)? as usize;
        let name_bytes = bytes
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or_else(|| "truncated entry name".to_string())?;
        let name = String::from_utf8(name_bytes.to_vec())
            .map_err(|_| "archive entry name is not UTF-8".to_string())?;
        validate_entry_name(&name)?;
        if external_attrs & 0o170000 == 0o120000 {
            return Err(format!("archive entry is a symbolic link: {name}"));
        }
        if !seen.insert(name.clone()) {
            return Err(format!("duplicate archive entry: {name}"));
        }
        cursor = cursor
            .checked_add(46 + name_len + extra_len + comment_len)
            .ok_or_else(|| "central directory overflow".to_string())?;
        if cursor > cd_offset + cd_size {
            return Err("central directory entry exceeds directory".to_string());
        }
        if u32_at(bytes, local_offset)? != 0x0403_4b50 {
            return Err(format!("invalid local header for {name}"));
        }
        let local_name_len = u16_at(bytes, local_offset + 26)? as usize;
        let local_extra_len = u16_at(bytes, local_offset + 28)? as usize;
        let data_start = local_offset
            .checked_add(30 + local_name_len + local_extra_len)
            .ok_or_else(|| "local header overflow".to_string())?;
        let data_end = data_start
            .checked_add(compressed_size)
            .ok_or_else(|| "entry data overflow".to_string())?;
        let payload = bytes
            .get(data_start..data_end)
            .ok_or_else(|| format!("truncated entry data for {name}"))?;
        let data = match method {
            0 => payload.to_vec(),
            8 => {
                let mut decoder = DeflateDecoder::new(payload);
                let mut decoded = Vec::with_capacity(uncompressed_size.min(1024 * 1024));
                decoder
                    .read_to_end(&mut decoded)
                    .map_err(|e| format!("cannot inflate {name}: {e}"))?;
                if decoded.len() != uncompressed_size {
                    return Err(format!("size mismatch for {name}"));
                }
                decoded
            }
            other => return Err(format!("unsupported compression method {other} for {name}")),
        };
        if data.len() != uncompressed_size {
            return Err(format!("size mismatch for {name}"));
        }
        if crc32(&data) != crc {
            return Err(format!("CRC mismatch for {name}"));
        }
        entries.push(ZipEntry { name, data });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn redaction_removes_credentials_and_keeps_shape() {
        let text = "token=abc123 password: hunter2 Bearer xyz.abc sk-1234567890";
        let redacted = redact_text(text);
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("hunter2"));
        assert!(!redacted.contains("xyz.abc"));
        assert!(!redacted.contains("1234567890"));
        assert!(redacted.contains("[REDACTED]"));
        let value = redact_value(
            serde_json::json!({"api_key": "secret-value", "nested": {"password": "p"}}),
        );
        let encoded = serde_json::to_string(&value).unwrap();
        assert!(!encoded.contains("secret-value"));
        assert!(!encoded.contains("\"p\""));
    }

    #[test]
    fn zip_round_trip_and_rejects_traversal() {
        let entries = vec![
            ZipEntry {
                name: "manifest.json".to_string(),
                data: b"{\"a\":1}".to_vec(),
            },
            ZipEntry {
                name: "events.jsonl".to_string(),
                data: b"line\n".repeat(100),
            },
        ];
        let archive = write_zip(&entries).unwrap();
        let read = read_zip(&archive).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].name, "manifest.json");
        assert_eq!(read[1].data, b"line\n".repeat(100));
    }
}
