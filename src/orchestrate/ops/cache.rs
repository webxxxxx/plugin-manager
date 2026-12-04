//! 步骤级缓存（#594）：按 (target, 解析后的输入, 服务 binding) 的内容哈希
//! 复用只读步骤的输出。
//!
//! 条目是纯 advisory 的：丢了只损失命中率，不影响任何 run 记录。磁盘布局
//! 与 blob 类似——`<data>/flow-cache/<前两位>/<key>.json`，条目超过
//! [`MAX_ENTRY_BYTES`] 就不缓存（大值交给 blob）。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;
use sha2::{Digest, Sha256};

/// 单条缓存值的上限；超过就不缓存（与记录 inline 预览同量级）。
pub(crate) const MAX_ENTRY_BYTES: usize = 1024 * 1024;

pub(crate) struct CacheStore {
    dir: PathBuf,
    max_entries: usize,
}

impl CacheStore {
    pub fn new(data_dir: &Path, max_entries: usize) -> CacheStore {
        CacheStore {
            dir: data_dir.join("flow-cache"),
            max_entries: max_entries.max(1),
        }
    }

    /// 键 = sha256(target, 解析后的输入, 目标契约版本)；版本变了就不命中。
    pub fn key(service: &str, capability: &str, input: &Value, version: Option<&str>) -> String {
        let mut hasher = Sha256::new();
        hasher.update(service.as_bytes());
        hasher.update([0]);
        hasher.update(capability.as_bytes());
        hasher.update([0]);
        hasher.update(serde_json::to_vec(input).unwrap_or_default());
        hasher.update([0]);
        if let Some(version) = version {
            hasher.update(version.as_bytes());
        }
        let digest = hasher.finalize();
        let mut key = String::with_capacity(64);
        for byte in digest {
            key.push_str(&format!("{byte:02x}"));
        }
        key
    }

    /// 读一条；命中时 touch mtime（LRU）。
    pub fn get(&self, key: &str) -> Option<Value> {
        let path = self.path(key)?;
        let bytes = fs::read(&path).ok()?;
        let value = serde_json::from_slice(&bytes).ok()?;
        if let Ok(file) = fs::File::options().append(true).open(&path) {
            let _ = file.set_times(fs::FileTimes::new().set_modified(SystemTime::now()));
        }
        Some(value)
    }

    /// 写一条；超过上限的值返回 `Ok(false)`（不缓存）。
    pub fn put(&self, key: &str, value: &Value) -> Result<bool, std::io::Error> {
        let bytes =
            serde_json::to_vec(value).map_err(|error| std::io::Error::other(error.to_string()))?;
        if bytes.len() > MAX_ENTRY_BYTES {
            return Ok(false);
        }
        let path = self
            .path(key)
            .ok_or_else(|| std::io::Error::other("invalid cache key"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &bytes)?;
        fs::rename(&tmp, &path)?;
        self.evict()?;
        Ok(true)
    }

    /// 条目数超上限时按最久未用（mtime）淘汰。
    fn evict(&self) -> Result<(), std::io::Error> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(_) => return Ok(()),
        };
        let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
        // 条目按键前两位分子目录存放；两层都要数到。
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Ok(inner) = fs::read_dir(&path) {
                    for file in inner.flatten() {
                        let file_path = file.path();
                        if file_path.is_file() {
                            let modified = file
                                .metadata()
                                .and_then(|meta| meta.modified())
                                .unwrap_or(SystemTime::UNIX_EPOCH);
                            files.push((modified, file_path));
                        }
                    }
                }
            } else if path.is_file() {
                let modified = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((modified, path));
            }
        }
        if files.len() <= self.max_entries {
            return Ok(());
        }
        files.sort_by_key(|(modified, _)| *modified);
        let remove = files.len() - self.max_entries;
        for (_, path) in files.into_iter().take(remove) {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    fn path(&self, key: &str) -> Option<PathBuf> {
        if key.len() < 2 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        Some(self.dir.join(&key[..2]).join(format!("{key}.json")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store(dir: &std::path::Path, max: usize) -> CacheStore {
        CacheStore::new(dir, max)
    }

    #[test]
    fn a_value_round_trips_under_its_key() {
        let dir = crate::platform::test_support::TempDir::new();
        let store = store(dir.path(), 10);
        let key = CacheStore::key("svc", "get", &json!({"x": 1}), None);
        assert!(store.get(&key).is_none());
        assert!(store.put(&key, &json!({"v": 2})).expect("put"));
        assert_eq!(store.get(&key), Some(json!({"v": 2})));
    }

    #[test]
    fn the_key_covers_target_input_and_version() {
        let base = CacheStore::key("svc", "get", &json!({"x": 1}), Some("1.0.0"));
        assert_ne!(
            base,
            CacheStore::key("svc", "get", &json!({"x": 2}), Some("1.0.0"))
        );
        assert_ne!(
            base,
            CacheStore::key("svc", "get", &json!({"x": 1}), Some("1.1.0"))
        );
        assert_ne!(
            base,
            CacheStore::key("svc", "put", &json!({"x": 1}), Some("1.0.0"))
        );
        assert_eq!(
            base,
            CacheStore::key("svc", "get", &json!({"x": 1}), Some("1.0.0"))
        );
    }

    #[test]
    fn a_hit_touches_the_entry_so_lru_keeps_it() {
        let dir = crate::platform::test_support::TempDir::new();
        let store = store(dir.path(), 2);
        let a = CacheStore::key("svc", "get", &json!({"n": 1}), None);
        let b = CacheStore::key("svc", "get", &json!({"n": 2}), None);
        let c = CacheStore::key("svc", "get", &json!({"n": 3}), None);
        store.put(&a, &json!(1)).expect("put a");
        std::thread::sleep(std::time::Duration::from_millis(20));
        store.put(&b, &json!(2)).expect("put b");
        std::thread::sleep(std::time::Duration::from_millis(20));
        // 命中 a 会 touch 它的 mtime，于是淘汰的是 b。
        assert_eq!(store.get(&a), Some(json!(1)));
        std::thread::sleep(std::time::Duration::from_millis(20));
        store.put(&c, &json!(3)).expect("put c");
        assert_eq!(store.get(&a), Some(json!(1)), "the touched entry survives");
        assert_eq!(store.get(&b), None, "the untouched entry is evicted");
        assert_eq!(store.get(&c), Some(json!(3)));
    }

    #[test]
    fn an_oversized_value_is_not_cached() {
        let dir = crate::platform::test_support::TempDir::new();
        let store = store(dir.path(), 10);
        let key = CacheStore::key("svc", "get", &json!({}), None);
        let big = json!("x".repeat(MAX_ENTRY_BYTES + 1));
        assert!(!store.put(&key, &big).expect("put"));
        assert!(store.get(&key).is_none());
    }

    #[test]
    fn eviction_keeps_the_newest_entries() {
        let dir = crate::platform::test_support::TempDir::new();
        let store = store(dir.path(), 2);
        let keys: Vec<String> = (0..3)
            .map(|n| CacheStore::key("svc", "get", &json!({"n": n}), None))
            .collect();
        for (n, key) in keys.iter().enumerate() {
            store.put(key, &json!({"n": n})).expect("put");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let present: Vec<bool> = keys.iter().map(|key| store.get(key).is_some()).collect();
        assert_eq!(
            present,
            vec![false, true, true],
            "the oldest entry is evicted"
        );
    }
}
