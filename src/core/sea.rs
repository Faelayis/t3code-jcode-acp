//! Pure-Rust reader for Node.js Single Executable Application (SEA) binaries.
//!
//! Locates `NODE_SEA_BLOB` inside standalone T3 Code executables (ELF64 `.note.node.sea` on Linux
//! or magic-scanned fallback on other binary formats), indexes embedded `.mjs` asset byte ranges,
//! and fits patched JS assets into the exact original byte span so zero ELF/PE headers change.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Node.js SEA blob magic (`0x0143da20`, little-endian).
const NODE_SEA_MAGIC: u32 = 0x0143_da20;
/// SEA flag bit indicating an embedded V8 code cache follows `main_code`.
const SEA_FLAG_USE_CODE_CACHE: u32 = 1 << 2;
/// SEA flag bit indicating an embedded asset map is present.
const SEA_FLAG_INCLUDE_ASSETS: u32 = 1 << 3;
/// ELF64 section type `SHT_NOTE`.
const SHT_NOTE: u32 = 7;

/// Exact byte range of an embedded asset inside a standalone Node SEA binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeaAssetSpan {
    /// Absolute byte offset from the start of the executable file.
    pub offset: u64,
    /// Exact byte length of the asset payload.
    pub len: u64,
}

/// Indexed view of assets embedded inside a Node.js SEA executable (`NODE_SEA_BLOB`).
#[derive(Debug, Clone)]
pub struct SeaArchive {
    path: PathBuf,
    assets: HashMap<String, SeaAssetSpan>,
}

impl SeaArchive {
    /// Opens `path`, locates `NODE_SEA_BLOB`, and indexes all embedded SEA assets.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut file = File::open(&path)?;
        let (blob_offset, blob_len) = find_sea_blob_range(&mut file)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Executable does not contain a NODE_SEA_BLOB section",
            )
        })?;
        let assets = parse_sea_asset_spans(&mut file, blob_offset, blob_len)?;
        Ok(Self { path, assets })
    }

    /// Returns all asset keys stored in `NODE_SEA_BLOB`.
    pub fn list_assets(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.assets.keys().cloned().collect();
        keys.sort();
        keys
    }

    /// Returns the exact file byte span of asset `key`, if present.
    pub fn asset_span(&self, key: &str) -> Option<SeaAssetSpan> {
        self.assets.get(key).copied()
    }

    /// Reads the raw bytes of asset `key` directly from the executable.
    pub fn read_asset(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(span) = self.assets.get(key).copied() else {
            return Ok(None);
        };
        let len = usize::try_from(span.len).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "SEA asset length overflows usize",
            )
        })?;
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(span.offset))?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf)?;
        Ok(Some(buf))
    }
}

/// Fits `patched` JS into `target_len` exact bytes without changing SEA/ELF offsets.
///
/// If `patched` is larger than `target_len`, strips bundler pure-call comments (`/* @__PURE__ */`
/// and `/*#__PURE__*/`, replacing each with a single ASCII space so adjacent tokens never merge).
/// Remaining slack is padded with trailing ASCII spaces.
pub fn fit_exact_byte_len(patched: &str, target_len: usize) -> Result<Vec<u8>, String> {
    let mut text = patched.to_string();
    if text.len() > target_len {
        for marker in ["/* @__PURE__ */", "/*#__PURE__*/"] {
            if text.len() <= target_len {
                break;
            }
            text = replace_comment_up_to(&text, marker, text.len() - target_len);
        }
    }
    let mut bytes = text.into_bytes();
    if bytes.len() > target_len {
        return Err(format!(
            "Patched SEA runtimeLayer exceeds original asset slot by {} bytes ({} > {})",
            bytes.len() - target_len,
            bytes.len(),
            target_len
        ));
    }
    if bytes.len() < target_len {
        bytes.resize(target_len, b' ');
    }
    Ok(bytes)
}

/// Replaces occurrences of `marker` with `" "` until at least `bytes_to_save` bytes are reclaimed.
fn replace_comment_up_to(source: &str, marker: &str, bytes_to_save: usize) -> String {
    let per_hit = marker.len().saturating_sub(1);
    if per_hit == 0 || bytes_to_save == 0 {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len());
    let mut saved = 0usize;
    let mut cursor = 0usize;
    while saved < bytes_to_save {
        let Some(rel) = source[cursor..].find(marker) else {
            break;
        };
        let abs = cursor + rel;
        out.push_str(&source[cursor..abs]);
        out.push(' ');
        cursor = abs + marker.len();
        saved += per_hit;
    }
    out.push_str(&source[cursor..]);
    out
}

/// Locates the `(file_offset, byte_len)` of `NODE_SEA_BLOB` inside `file`.
fn find_sea_blob_range(file: &mut File) -> io::Result<Option<(u64, u64)>> {
    let file_len = file.metadata()?.len();
    if file_len < 64 {
        return Ok(None);
    }
    let mut ident = [0u8; 64];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut ident)?;

    // Fast path: ELF64 little-endian `.note.node.sea` section header lookup (<1 ms on 170 MB).
    if &ident[0..4] == b"\x7fELF" && ident[4] == 2 && ident[5] == 1 {
        if let Some(range) = find_elf64_sea_note(file, &ident, file_len)? {
            return Ok(Some(range));
        }
    }

    // Fallback: chunked magic scan for stripped ELF or non-ELF (e.g. PE `t3.exe`) executables.
    scan_sea_blob_magic(file, file_len)
}

/// Parses ELF64 section headers to locate a `SHT_NOTE` containing `NODE_SEA_BLOB`.
fn find_elf64_sea_note(
    file: &mut File,
    ehdr: &[u8; 64],
    file_len: u64,
) -> io::Result<Option<(u64, u64)>> {
    let e_shoff = read_u64_le(ehdr, 40);
    let e_shentsize = u64::from(read_u16_le(ehdr, 58));
    let e_shnum = u64::from(read_u16_le(ehdr, 60));
    if e_shoff == 0 || e_shentsize < 64 || e_shnum == 0 {
        return Ok(None);
    }
    let Some(sh_table_end) = e_shoff.checked_add(e_shentsize.saturating_mul(e_shnum)) else {
        return Ok(None);
    };
    if sh_table_end > file_len || e_shnum > 4096 {
        return Ok(None);
    }

    let mut sh_buf = vec![0u8; e_shentsize as usize];
    for idx in 0..e_shnum {
        let off = e_shoff + idx * e_shentsize;
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(&mut sh_buf)?;
        let sh_type = read_u32_le(&sh_buf, 4);
        if sh_type != SHT_NOTE {
            continue;
        }
        let sh_offset = read_u64_le(&sh_buf, 24);
        let sh_size = read_u64_le(&sh_buf, 32);
        if sh_size < 16 || sh_offset.saturating_add(sh_size) > file_len {
            continue;
        }
        if let Some(found) = find_note_in_section(file, sh_offset, sh_size)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Walks ELF note entries inside a single `SHT_NOTE` section looking for `NODE_SEA_BLOB`.
fn find_note_in_section(
    file: &mut File,
    sec_offset: u64,
    sec_size: u64,
) -> io::Result<Option<(u64, u64)>> {
    let sec_end = sec_offset.saturating_add(sec_size);
    let mut cur = sec_offset;
    let mut hdr = [0u8; 12];
    while cur.saturating_add(12) <= sec_end {
        file.seek(SeekFrom::Start(cur))?;
        file.read_exact(&mut hdr)?;
        let namesz = u64::from(read_u32_le(&hdr, 0));
        let descsz = u64::from(read_u32_le(&hdr, 4));
        let aligned_name = align4(namesz);
        let aligned_desc = align4(descsz);
        let name_off = cur + 12;
        let desc_off = name_off.saturating_add(aligned_name);
        let next_off = desc_off.saturating_add(aligned_desc);
        if next_off > sec_end || namesz > 1024 {
            break;
        }
        if namesz > 0 {
            let mut name_buf = vec![0u8; namesz as usize];
            file.seek(SeekFrom::Start(name_off))?;
            file.read_exact(&mut name_buf)?;
            let trimmed = name_buf.strip_suffix(b"\0").unwrap_or(name_buf.as_slice());
            if trimmed == b"NODE_SEA_BLOB" && descsz >= 16 {
                return Ok(Some((desc_off, descsz)));
            }
        }
        if next_off <= cur {
            break;
        }
        cur = next_off;
    }
    Ok(None)
}

/// Chunked fallback scan for `NODE_SEA_MAGIC` when ELF section headers are absent.
fn scan_sea_blob_magic(file: &mut File, file_len: u64) -> io::Result<Option<(u64, u64)>> {
    let needle = NODE_SEA_MAGIC.to_le_bytes();
    const CHUNK_SIZE: usize = 4 * 1024 * 1024;
    const OVERLAP: usize = 64;
    let mut buf = vec![0u8; CHUNK_SIZE + OVERLAP];
    let mut offset = 0u64;
    while offset < file_len {
        let to_read = usize::try_from((file_len - offset).min((CHUNK_SIZE + OVERLAP) as u64))
            .unwrap_or(CHUNK_SIZE);
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buf[..to_read])?;
        let mut pos = 0usize;
        while pos + 4 <= to_read {
            let Some(rel) = buf[pos..to_read].windows(4).position(|w| w == needle) else {
                break;
            };
            let cand_off = offset + (pos + rel) as u64;
            let remaining = file_len.saturating_sub(cand_off);
            if remaining >= 32
                && parse_sea_asset_spans(file, cand_off, remaining).is_ok_and(|m| !m.is_empty())
            {
                return Ok(Some((cand_off, remaining)));
            }
            pos += rel + 1;
        }
        if offset + (to_read as u64) >= file_len {
            break;
        }
        offset += CHUNK_SIZE as u64;
    }
    Ok(None)
}

/// Parses a `NODE_SEA_BLOB` starting at `blob_offset` and returns all asset file spans.
fn parse_sea_asset_spans(
    file: &mut File,
    blob_offset: u64,
    blob_len: u64,
) -> io::Result<HashMap<String, SeaAssetSpan>> {
    let blob_end = blob_offset.saturating_add(blob_len);
    if blob_len < 24 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "NODE_SEA_BLOB too small",
        ));
    }
    let mut hdr = [0u8; 10];
    file.seek(SeekFrom::Start(blob_offset))?;
    file.read_exact(&mut hdr)?;
    let magic = read_u32_le(&hdr, 0);
    if magic != NODE_SEA_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid NODE_SEA_BLOB magic: {magic:#x}"),
        ));
    }
    let flags = read_u32_le(&hdr, 4);
    if (flags & SEA_FLAG_INCLUDE_ASSETS) == 0 {
        return Ok(HashMap::new());
    }

    // Node 24/25+ prepends 2 header bytes (`exec_argv_extension`, `main_format`) before `main_path`;
    // older Node 20–23 starts `main_path` immediately at offset 8.
    if let Ok(map) = parse_sea_body(file, blob_offset + 10, blob_end, flags) {
        return Ok(map);
    }
    parse_sea_body(file, blob_offset + 8, blob_end, flags)
}

/// Parses `main_path`, `main_code`, optional code cache, and the asset table from `start_off`.
fn parse_sea_body(
    file: &mut File,
    start_off: u64,
    blob_end: u64,
    flags: u32,
) -> io::Result<HashMap<String, SeaAssetSpan>> {
    let mut cur = start_off;
    let main_path_bytes = read_len_prefixed_bytes(file, &mut cur, blob_end, 4096)?;
    let main_path = std::str::from_utf8(&main_path_bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "SEA main_path is not valid UTF-8",
        )
    })?;
    if main_path.is_empty()
        || !main_path
            .bytes()
            .all(|b| (0x20..=0x7e).contains(&b) || b >= 0x80)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SEA main_path contains invalid characters",
        ));
    }

    // Skip `main_code` and optional `code_cache` without allocating their payloads.
    let _main_code_span = skip_len_prefixed_span(file, &mut cur, blob_end)?;
    if (flags & SEA_FLAG_USE_CODE_CACHE) != 0 {
        let _code_cache_span = skip_len_prefixed_span(file, &mut cur, blob_end)?;
    }

    let asset_count = read_u64_at(file, &mut cur, blob_end)?;
    if asset_count > 65_536 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SEA asset count out of bounds",
        ));
    }

    let mut assets = HashMap::with_capacity(asset_count as usize);
    for _ in 0..asset_count {
        let key_bytes = read_len_prefixed_bytes(file, &mut cur, blob_end, 4096)?;
        let key = String::from_utf8(key_bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "SEA asset key is not UTF-8")
        })?;
        let span = skip_len_prefixed_span(file, &mut cur, blob_end)?;
        assets.insert(key, span);
    }
    Ok(assets)
}

fn read_u64_at(file: &mut File, cur: &mut u64, end: u64) -> io::Result<u64> {
    if cur.saturating_add(8) > end {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Unexpected EOF reading SEA u64",
        ));
    }
    let mut buf = [0u8; 8];
    file.seek(SeekFrom::Start(*cur))?;
    file.read_exact(&mut buf)?;
    *cur += 8;
    Ok(u64::from_le_bytes(buf))
}

fn read_len_prefixed_bytes(
    file: &mut File,
    cur: &mut u64,
    end: u64,
    max_len: usize,
) -> io::Result<Vec<u8>> {
    let len = read_u64_at(file, cur, end)?;
    let len_usize = usize::try_from(len).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "SEA field length overflows usize",
        )
    })?;
    if len_usize > max_len || cur.saturating_add(len) > end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SEA field length out of bounds",
        ));
    }
    let mut buf = vec![0u8; len_usize];
    file.seek(SeekFrom::Start(*cur))?;
    file.read_exact(&mut buf)?;
    *cur += len;
    Ok(buf)
}

fn skip_len_prefixed_span(file: &mut File, cur: &mut u64, end: u64) -> io::Result<SeaAssetSpan> {
    let len = read_u64_at(file, cur, end)?;
    if cur.saturating_add(len) > end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SEA asset span out of bounds",
        ));
    }
    let span = SeaAssetSpan { offset: *cur, len };
    *cur += len;
    Ok(span)
}

fn align4(n: u64) -> u64 {
    (n + 3) & !3
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

/// Writes a minimal valid ELF64 file containing a `.note.node.sea` (`NODE_SEA_BLOB`) section
/// for integration tests.
pub fn write_minimal_sea_elf(
    path: impl AsRef<Path>,
    main_code: &[u8],
    assets: &[(&str, &[u8])],
) -> io::Result<()> {
    let mut blob = Vec::new();
    blob.extend_from_slice(&NODE_SEA_MAGIC.to_le_bytes());
    let flags: u32 = 0x01 | SEA_FLAG_INCLUDE_ASSETS | (1 << 4);
    blob.extend_from_slice(&flags.to_le_bytes());
    blob.push(1); // exec_argv_extension
    blob.push(1); // main_format = module

    let main_path = b"/test/apps/server/dist-exe/bin.mjs";
    blob.extend_from_slice(&(main_path.len() as u64).to_le_bytes());
    blob.extend_from_slice(main_path);
    blob.extend_from_slice(&(main_code.len() as u64).to_le_bytes());
    blob.extend_from_slice(main_code);

    blob.extend_from_slice(&(assets.len() as u64).to_le_bytes());
    for (k, v) in assets {
        blob.extend_from_slice(&(k.len() as u64).to_le_bytes());
        blob.extend_from_slice(k.as_bytes());
        blob.extend_from_slice(&(v.len() as u64).to_le_bytes());
        blob.extend_from_slice(v);
    }
    blob.extend_from_slice(&0u64.to_le_bytes()); // exec_argv count

    // Build ELF note payload: namesz, descsz, type, "NODE_SEA_BLOB\0" (aligned to 4), blob (aligned to 4).
    let note_name = b"NODE_SEA_BLOB\0";
    let mut note = Vec::new();
    note.extend_from_slice(&(note_name.len() as u32).to_le_bytes());
    note.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    note.extend_from_slice(&0u32.to_le_bytes());
    note.extend_from_slice(note_name);
    while note.len() % 4 != 0 {
        note.push(0);
    }
    note.extend_from_slice(&blob);
    while note.len() % 4 != 0 {
        note.push(0);
    }

    let note_offset = 64u64;
    let sh_offset = note_offset + note.len() as u64;

    // Minimal 64-byte ELF64 little-endian header with 2 section headers (NULL + SHT_NOTE).
    let mut ehdr = [0u8; 64];
    ehdr[0..4].copy_from_slice(b"\x7fELF");
    ehdr[4] = 2; // ELFCLASS64
    ehdr[5] = 1; // ELFDATA2LSB
    ehdr[6] = 1; // EV_CURRENT
    ehdr[40..48].copy_from_slice(&sh_offset.to_le_bytes());
    ehdr[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    ehdr[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
    ehdr[60..62].copy_from_slice(&2u16.to_le_bytes()); // e_shnum

    let sh_null = [0u8; 64];
    let mut sh_note = [0u8; 64];
    sh_note[4..8].copy_from_slice(&SHT_NOTE.to_le_bytes());
    sh_note[24..32].copy_from_slice(&note_offset.to_le_bytes());
    sh_note[32..40].copy_from_slice(&(note.len() as u64).to_le_bytes());

    let mut out = Vec::with_capacity(64 + note.len() + 128);
    out.extend_from_slice(&ehdr);
    out.extend_from_slice(&note);
    out.extend_from_slice(&sh_null);
    out.extend_from_slice(&sh_note);

    if let Some(parent) = path.as_ref().parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, out)
}
