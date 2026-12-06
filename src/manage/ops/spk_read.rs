//! `.spk` 的 ustar 读取（ADR-0050 的发布包 `core/` 目录）。
//!
//! `.spk` 是未压缩的 ustar 子集：512 字节头，只收普通文件与目录。宿主安装/升级
//! 时用它把发布包 `core/` 里的包读到内存，再落到 `data/cores`。解析失败返回
//! `Err`：一个坏包只该让那一个包跳过，不该让宿主安装 panic。
//!
//! The module is standard-library only and deliberately does not verify the tar
//! checksum: the entry shape (name/size/typeflag) is all the release step
//! reads, and the package's own signature/`SHA256SUMS` checks happen in CI.

use std::path::Path;

pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) dir: bool,
    pub(crate) data: Vec<u8>,
}

/// Parse the entries of an uncompressed ustar archive.
pub(crate) fn parse(bytes: &[u8]) -> Result<Vec<Entry>, String> {
    let mut offset = 0;
    let mut entries = Vec::new();
    while offset + 512 <= bytes.len() {
        let header = &bytes[offset..offset + 512];
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        let name = cstr(&header[..100]);
        let size = octal(&header[124..136]).ok_or_else(|| format!("bad tar size for {name:?}"))?;
        let kind = header[156];
        let data_start = offset + 512;
        let data_end = data_start
            .checked_add(size)
            .ok_or_else(|| format!("tar entry {name:?} overflows"))?;
        if data_end > bytes.len() {
            return Err(format!("truncated tar entry {name:?}"));
        }
        if !(kind == 0 || kind == b'0' || kind == b'5') {
            return Err(format!("unsupported tar entry type {:?}", kind as char));
        }
        let dir = kind == b'5' || name.ends_with('/');
        entries.push(Entry {
            name: name.trim_end_matches('/').to_string(),
            dir,
            data: bytes[data_start..data_end].to_vec(),
        });
        offset = data_start + size.div_ceil(512) * 512;
    }
    Ok(entries)
}

/// Read one `.spk` from disk. `Err` carries the read or parse failure.
pub(crate) fn read_spk(path: &Path) -> Result<Vec<Entry>, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    parse(&bytes)
}

fn cstr(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn octal(bytes: &[u8]) -> Option<usize> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_matches(|character: char| character == '\0' || character == ' ');
    if text.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(text, 8).ok()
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
        block[100..107].copy_from_slice(b"0000755");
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
        let entries = parse(&bytes).expect("parse");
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
        let entries = read_spk(&path).expect("read");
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
    fn a_truncated_entry_is_an_error() {
        let mut bytes = header("big", 4096, b'0');
        bytes.extend_from_slice(b"short");
        let error = parse(&bytes).err().expect("truncated entry must fail");
        assert!(error.contains("truncated"), "{error}");
    }

    #[test]
    fn an_unsupported_entry_type_is_an_error() {
        let bytes = header("link", 0, b'2');
        let error = parse(&bytes).err().expect("link entry must fail");
        assert!(error.contains("unsupported"), "{error}");
    }

    #[test]
    fn octal_reads_padded_fields() {
        assert_eq!(octal(b"00000000123\0"), Some(0o123));
        assert_eq!(octal(b"00000000000 "), Some(0));
        assert_eq!(octal(b"\0\0\0\0\0\0\0\0\0\0\0\0"), Some(0));
        assert_eq!(octal(b"not-octal"), None);
    }
}
