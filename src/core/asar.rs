//! Pure-Rust Electron ASAR archive reader and streaming rewriter (zero C dependencies).
//!
//! Supports:
//! - Reading the 16-byte Chromium Pickle header and UTF-8 JSON directory index without loading
//!   the full archive payload into memory.
//! - Extracting individual packed files by slash-separated archive path.
//! - Rewriting an archive with a map of replaced file contents while streaming all unchanged
//!   files directly from disk, updating byte offsets and SHA-256 block integrity metadata.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Default Electron ASAR integrity block size (4 MiB).
const DEFAULT_INTEGRITY_BLOCK_SIZE: usize = 4 * 1024 * 1024;
/// Sanity cap on ASAR JSON header size (64 MiB) to reject corrupt or non-ASAR inputs safely.
const MAX_ASAR_HEADER_BYTES: usize = 64 * 1024 * 1024;
/// Reusable buffer size for streaming unchanged entries during archive repacks.
const STREAM_COPY_BUF_BYTES: usize = 64 * 1024;

/// Computes lowercase hex SHA-256 digest for `data`.
fn sha256_hex_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Computes `@electron/asar`-compatible SHA-256 block integrity metadata for `data`.
fn compute_entry_integrity(data: &[u8], block_size: usize) -> Value {
    let effective_block_size = block_size.max(1);
    let hash = sha256_hex_bytes(data);
    let blocks: Vec<String> = if data.is_empty() {
        vec![sha256_hex_bytes(b"")]
    } else {
        data.chunks(effective_block_size)
            .map(sha256_hex_bytes)
            .collect()
    };
    json!({
        "algorithm": "SHA256",
        "hash": hash,
        "blockSize": effective_block_size,
        "blocks": blocks,
    })
}

/// Parsed Electron ASAR archive index backed by a file path on disk.
#[derive(Debug, Clone)]
pub struct AsarArchive {
    /// Source `.asar` file path on disk.
    pub path: PathBuf,
    /// Byte offset where the concatenated file payload begins (`8 + header_size`).
    pub payload_start: u64,
    /// Parsed root JSON directory tree (`{"files": {...}}`).
    pub header: Value,
}

/// Internal record describing one packed file entry to emit during archive rewrite.
struct PackedEntryPlan {
    /// Archive-relative forward-slash path (e.g. `"apps/server/dist/runtimeLayer.mjs"`).
    rel_path: String,
    /// Byte offset relative to `self.payload_start` in the source archive.
    old_offset: u64,
    /// Byte length in the source archive.
    old_size: u64,
}

impl AsarArchive {
    /// Opens an `.asar` file and parses its 16-byte Pickle header and JSON index.
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut hdr = [0u8; 16];
        file.read_exact(&mut hdr)?;

        let pickle_payload_size = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let header_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let _header_obj_size = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let string_len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;

        if pickle_payload_size != 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid ASAR header pickle size: {pickle_payload_size}"),
            ));
        }
        if string_len == 0 || string_len > MAX_ASAR_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ASAR JSON header length out of bounds: {string_len}"),
            ));
        }
        let aligned_len = (string_len + 3) & !3;
        if (header_size as usize) < 8 + aligned_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ASAR header_size is smaller than aligned JSON index",
            ));
        }

        let mut json_buf = vec![0u8; string_len];
        file.read_exact(&mut json_buf)?;
        let header: Value = serde_json::from_slice(&json_buf).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Malformed ASAR JSON index: {err}"),
            )
        })?;
        if header.get("files").and_then(|v| v.as_object()).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ASAR root object missing 'files' directory",
            ));
        }

        Ok(Self {
            path: path.to_path_buf(),
            payload_start: 8 + u64::from(header_size),
            header,
        })
    }

    /// Resolves a slash-separated relative path inside `self.header` to its entry object.
    fn lookup_entry<'a>(&'a self, rel_path: &str) -> Option<&'a Map<String, Value>> {
        let mut current = self.header.as_object()?;
        let parts: Vec<&str> = rel_path
            .split(['/', '\\'])
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return Some(current);
        }
        for (idx, part) in parts.iter().enumerate() {
            let files = current.get("files")?.as_object()?;
            let entry = files.get(*part)?.as_object()?;
            if idx + 1 == parts.len() {
                return Some(entry);
            }
            current = entry;
        }
        None
    }

    /// Lists direct child entry names under directory `dir_path` (empty string lists archive root).
    pub fn list_dir(&self, dir_path: &str) -> Vec<String> {
        let Some(dir_entry) = self.lookup_entry(dir_path) else {
            return Vec::new();
        };
        let Some(files) = dir_entry.get("files").and_then(|v| v.as_object()) else {
            return Vec::new();
        };
        let mut names: Vec<String> = files.keys().cloned().collect();
        names.sort();
        names
    }

    /// Reads the raw bytes of a packed file by archive-relative path, or `Ok(None)` if absent.
    pub fn read_file(&self, rel_path: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(entry) = self.lookup_entry(rel_path) else {
            return Ok(None);
        };
        if entry.get("unpacked").and_then(|v| v.as_bool()) == Some(true) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("ASAR entry '{rel_path}' is unpacked"),
            ));
        }
        let Some(size) = entry.get("size").and_then(|v| v.as_u64()) else {
            return Ok(None);
        };
        let Some(offset) = entry
            .get("offset")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ASAR entry '{rel_path}' missing valid numeric offset"),
            ));
        };
        let size_usize = usize::try_from(size).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ASAR entry '{rel_path}' exceeds addressable memory"),
            )
        })?;

        let mut file = File::open(&self.path)?;
        let file_len = file.metadata()?.len();
        let abs_offset = self.payload_start.checked_add(offset).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ASAR entry '{rel_path}' offset overflows u64"),
            )
        })?;
        let end = abs_offset.checked_add(size).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ASAR entry '{rel_path}' end offset overflows u64"),
            )
        })?;
        if end > file_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "ASAR entry '{rel_path}' ({abs_offset}..{end}) exceeds archive size ({file_len})"
                ),
            ));
        }
        file.seek(SeekFrom::Start(abs_offset))?;
        let mut buf = vec![0u8; size_usize];
        file.read_exact(&mut buf)?;
        Ok(Some(buf))
    }

    /// Rewrites this archive to `out_path`, substituting any files present in `replacements`
    /// while streaming unchanged entries directly from `self.path`.
    pub fn rewrite_with_replacements(
        &self,
        replacements: &HashMap<String, Vec<u8>>,
        out_path: &Path,
    ) -> io::Result<()> {
        let mut new_header = self.header.clone();
        let mut plans = Vec::new();
        let mut next_offset: u64 = 0;

        rewrite_dir_node(
            &mut new_header,
            "",
            replacements,
            &mut plans,
            &mut next_offset,
        )?;

        let header_bytes = serde_json::to_vec(&new_header).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Failed to serialize ASAR header: {err}"),
            )
        })?;
        let string_len = header_bytes.len();
        let aligned_len = (string_len + 3) & !3;
        let pad_len = aligned_len - string_len;
        let header_size = u32::try_from(8 + aligned_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ASAR header too large"))?;
        let header_obj_size = u32::try_from(4 + aligned_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ASAR header too large"))?;
        let string_len_u32 = u32::try_from(string_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ASAR header too large"))?;

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let out_file = File::create(out_path)?;
        let mut writer = BufWriter::new(out_file);
        writer.write_all(&4u32.to_le_bytes())?;
        writer.write_all(&header_size.to_le_bytes())?;
        writer.write_all(&header_obj_size.to_le_bytes())?;
        writer.write_all(&string_len_u32.to_le_bytes())?;
        writer.write_all(&header_bytes)?;
        if pad_len > 0 {
            writer.write_all(&vec![0u8; pad_len])?;
        }

        let mut src_file = File::open(&self.path)?;
        let mut copy_buf = vec![0u8; STREAM_COPY_BUF_BYTES];

        for plan in &plans {
            if let Some(replacement) = replacements.get(&plan.rel_path) {
                writer.write_all(replacement)?;
            } else if plan.old_size > 0 {
                let src_offset =
                    self.payload_start
                        .checked_add(plan.old_offset)
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("ASAR entry '{}' offset overflows u64", plan.rel_path),
                            )
                        })?;
                src_file.seek(SeekFrom::Start(src_offset))?;
                let mut remaining = plan.old_size;
                while remaining > 0 {
                    let to_read = usize::try_from(remaining.min(copy_buf.len() as u64))
                        .unwrap_or(copy_buf.len());
                    let n = src_file.read(&mut copy_buf[..to_read])?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!("Unexpected EOF copying ASAR entry '{}'", plan.rel_path),
                        ));
                    }
                    writer.write_all(&copy_buf[..n])?;
                    remaining -= n as u64;
                }
            }
        }

        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(())
    }
}

/// Recursively updates offsets, sizes, and SHA-256 block integrity inside `node` and records
/// the linear payload emission order in `plans`.
fn rewrite_dir_node(
    node: &mut Value,
    prefix: &str,
    replacements: &HashMap<String, Vec<u8>>,
    plans: &mut Vec<PackedEntryPlan>,
    next_offset: &mut u64,
) -> io::Result<()> {
    let Some(files) = node.get_mut("files").and_then(|v| v.as_object_mut()) else {
        return Ok(());
    };
    let mut keys: Vec<String> = files.keys().cloned().collect();
    keys.sort();

    for key in keys {
        let child_path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}/{key}")
        };
        let Some(entry) = files.get_mut(&key) else {
            continue;
        };
        if entry.get("files").is_some() {
            rewrite_dir_node(entry, &child_path, replacements, plans, next_offset)?;
            continue;
        }
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        // Skip unpacked files and symlinks (neither lives in the packed ASAR byte payload).
        if obj.get("unpacked").and_then(|v| v.as_bool()) == Some(true) || obj.contains_key("link") {
            continue;
        }
        let Some(old_offset) = obj
            .get("offset")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        let old_size = obj.get("size").and_then(|v| v.as_u64()).unwrap_or(0);

        let assigned_offset = *next_offset;
        obj.insert(
            "offset".to_string(),
            Value::String(assigned_offset.to_string()),
        );

        if let Some(new_bytes) = replacements.get(&child_path) {
            let new_size = new_bytes.len() as u64;
            obj.insert("size".to_string(), Value::from(new_size));
            if let Some(existing_integrity) = obj.get("integrity").and_then(|v| v.as_object()) {
                let block_size = existing_integrity
                    .get("blockSize")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(DEFAULT_INTEGRITY_BLOCK_SIZE);
                obj.insert(
                    "integrity".to_string(),
                    compute_entry_integrity(new_bytes, block_size),
                );
            }
            *next_offset += new_size;
        } else {
            *next_offset += old_size;
        }

        plans.push(PackedEntryPlan {
            rel_path: child_path,
            old_offset,
            old_size,
        });
    }
    Ok(())
}

/// Builds a minimal valid `.asar` archive in memory and writes it to `out_path` (primarily for tests).
pub fn write_minimal_asar(files: &[(&str, &[u8], bool)], out_path: &Path) -> io::Result<()> {
    let mut root_files = Map::new();
    let mut payload = Vec::new();

    for (rel_path, bytes, with_integrity) in files {
        let parts: Vec<&str> = rel_path
            .split(['/', '\\'])
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            continue;
        }
        let mut cursor = &mut root_files;
        for dir in &parts[..parts.len() - 1] {
            let entry = cursor
                .entry((*dir).to_string())
                .or_insert_with(|| json!({ "files": {} }));
            cursor = entry
                .as_object_mut()
                .and_then(|m| m.get_mut("files"))
                .and_then(|f| f.as_object_mut())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid dir path"))?;
        }
        let offset = payload.len();
        payload.extend_from_slice(bytes);
        let mut leaf = Map::new();
        leaf.insert("size".to_string(), Value::from(bytes.len() as u64));
        leaf.insert("offset".to_string(), Value::String(offset.to_string()));
        if *with_integrity {
            leaf.insert(
                "integrity".to_string(),
                compute_entry_integrity(bytes, DEFAULT_INTEGRITY_BLOCK_SIZE),
            );
        }
        cursor.insert(parts[parts.len() - 1].to_string(), Value::Object(leaf));
    }

    let header = json!({ "files": root_files });
    let header_bytes = serde_json::to_vec(&header)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let string_len = header_bytes.len();
    let aligned_len = (string_len + 3) & !3;
    let pad_len = aligned_len - string_len;
    let header_size = (8 + aligned_len) as u32;
    let header_obj_size = (4 + aligned_len) as u32;

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = BufWriter::new(File::create(out_path)?);
    file.write_all(&4u32.to_le_bytes())?;
    file.write_all(&header_size.to_le_bytes())?;
    file.write_all(&header_obj_size.to_le_bytes())?;
    file.write_all(&(string_len as u32).to_le_bytes())?;
    file.write_all(&header_bytes)?;
    if pad_len > 0 {
        file.write_all(&vec![0u8; pad_len])?;
    }
    file.write_all(&payload)?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn read_file_rejects_out_of_bounds_and_overflow_entries() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "t3j-asar-bounds-{}-{nanos}.asar",
            std::process::id()
        ));
        let header = json!({
            "files": {
                "too_big.txt": { "size": 999_999_999_u64, "offset": "0" },
                "overflow.txt": { "size": 16_u64, "offset": u64::MAX.to_string() }
            }
        });
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let aligned = (header_bytes.len() + 3) & !3;
        let pad = aligned - header_bytes.len();
        let mut f = File::create(&path).unwrap();
        f.write_all(&4u32.to_le_bytes()).unwrap();
        f.write_all(&((8 + aligned) as u32).to_le_bytes()).unwrap();
        f.write_all(&((4 + aligned) as u32).to_le_bytes()).unwrap();
        f.write_all(&(header_bytes.len() as u32).to_le_bytes())
            .unwrap();
        f.write_all(&header_bytes).unwrap();
        if pad > 0 {
            f.write_all(&vec![0u8; pad]).unwrap();
        }
        f.write_all(b"tiny").unwrap();
        drop(f);

        let archive = AsarArchive::open(&path).expect("open crafted asar");
        let err_big = archive
            .read_file("too_big.txt")
            .expect_err("out-of-bounds size must fail before allocation");
        assert_eq!(err_big.kind(), io::ErrorKind::UnexpectedEof);
        let err_ovf = archive
            .read_file("overflow.txt")
            .expect_err("u64::MAX offset must fail with InvalidData");
        assert_eq!(err_ovf.kind(), io::ErrorKind::InvalidData);

        let _ = fs::remove_file(&path);
    }
}
