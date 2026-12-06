//! The ustar reader the build uses to embed a core package (ADR-0050).
//!
//! `.spk` is an uncompressed ustar subset: 512-byte headers, regular files and
//! directories only. This module is compiled twice: by `build.rs` (to embed the
//! release artifact) and by the crate's tests (so the reader has a test seam).
//! It must stay std-only.

use std::fs;
use std::path::Path;

pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) dir: bool,
    pub(crate) data: Vec<u8>,
}

pub(crate) fn read_spk(path: &Path) -> Vec<Entry> {
    let bytes = fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    parse(&bytes)
}

/// Parse the entries of an uncompressed ustar archive. A truncated entry or an
/// unsupported entry type is a hard error: the build must not ship half a
/// package.
pub(crate) fn parse(bytes: &[u8]) -> Vec<Entry> {
    let mut offset = 0;
    let mut entries = Vec::new();
    while offset + 512 <= bytes.len() {
        let header = &bytes[offset..offset + 512];
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        let name = cstr(&header[..100]);
        let size = octal(&header[124..136]);
        let kind = header[156];
        let data_start = offset + 512;
        let data_end = data_start + size;
        assert!(data_end <= bytes.len(), "truncated tar entry {}", name);
        let dir = kind == b'5' || name.ends_with('/');
        let name = name.trim_end_matches('/').to_string();
        assert!(
            kind == 0 || kind == b'0' || kind == b'5',
            "unsupported tar entry type {:?}",
            kind as char
        );
        entries.push(Entry {
            name,
            dir,
            data: bytes[data_start..data_end].to_vec(),
        });
        offset = data_start + size.div_ceil(512) * 512;
    }
    entries
}

fn cstr(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn octal(bytes: &[u8]) -> usize {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_matches(|character: char| character == '\0' || character == ' ');
    if text.is_empty() {
        return 0;
    }
    usize::from_str_radix(text, 8).unwrap_or_else(|error| panic!("bad tar size {text:?}: {error}"))
}

pub(crate) fn safe_entry(name: &str) -> bool {
    !name.starts_with('/')
        && !name.contains('\\')
        && name
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One ustar header. The parser does not verify the checksum, so the field
    /// can stay blank; the shape (name/size/typeflag) is what it reads.
    fn header(name: &str, size: usize, kind: u8) -> Vec<u8> {
        let mut block = vec![0u8; 512];
        block[..name.len()].copy_from_slice(name.as_bytes());
        block[100..107].copy_from_slice(b"0000644");
        block[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        block[156] = kind;
        block
    }

    fn file(name: &str, data: &[u8]) -> Vec<u8> {
        let mut out = header(name, data.len(), b'0');
        out.extend_from_slice(data);
        out.extend(std::iter::repeat_n(0u8, (512 - data.len() % 512) % 512));
        out
    }

    #[test]
    fn files_directories_and_padding_round_trip() {
        let mut bytes = Vec::new();
        bytes.extend(file("manifest.json", b"{\"id\":\"mcp\"}"));
        bytes.extend(header("payload/", 0, b'5'));
        bytes.extend(file("payload/bin/agent", b"#!/bin/sh\n"));
        bytes.extend(vec![0u8; 1024]);
        let entries = parse(&bytes);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "manifest.json");
        assert!(!entries[0].dir);
        assert_eq!(entries[0].data, b"{\"id\":\"mcp\"}");
        assert!(entries[1].dir);
        assert_eq!(entries[1].name, "payload");
        assert_eq!(entries[2].data, b"#!/bin/sh\n");
    }

    #[test]
    fn read_spk_reads_the_archive_from_disk() {
        let directory = crate::platform::test_support::temp_dir()
            .join(format!("spk-read-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("demo.spk");
        let mut bytes = file("manifest.json", b"{}");
        bytes.extend(vec![0u8; 1024]);
        std::fs::write(&path, bytes).expect("write spk");
        let entries = read_spk(&path);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "manifest.json");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        for name in ["/etc/passwd", "../x", "a/../../x", "a\\b", ""] {
            assert!(!safe_entry(name), "{name:?}");
        }
        for name in ["manifest.json", "payload/bin/agent", "config/config"] {
            assert!(safe_entry(name), "{name:?}");
        }
    }

    #[test]
    fn a_truncated_entry_panics() {
        let mut bytes = header("big", 4096, b'0');
        bytes.extend_from_slice(b"short");
        let result = std::panic::catch_unwind(|| parse(&bytes));
        assert!(result.is_err());
    }

    #[test]
    fn octal_reads_padded_fields() {
        assert_eq!(octal(b"00000000123\0"), 0o123);
        assert_eq!(octal(b"00000000000 "), 0);
        assert_eq!(octal(b"\0\0\0\0\0\0\0\0\0\0\0\0"), 0);
    }
}
