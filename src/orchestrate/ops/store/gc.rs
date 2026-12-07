//! blob GC（#694）：按引用归属决定哪些内容寻址 blob 还活着。
//!
//! journal 是权威，但 output.pruned 只做逻辑删除：被 prune 的 blob 在事件与
//! 旧 snapshot 里仍有 sha256: 引用，不能按「是否出现」判活。这里把每条引用
//! 归到 (run, step, item) 或「永不 prune」两类：
//!
//! - run 输入、step 输入、通知参数、记录文件里的引用：永不 prune；
//! - step/item 的 output 引用：只有同一 run 的同一 owner 被 output.pruned
//!   标记才算死。
//!
//! owner 必须带 run：两条 run 恰好都有 step 叫 each、item 0 时，A 的 prune
//! 不能把 B 的输出判死。同一份内容被另一个 scope 引用时也不会误删
//! （ADR-0055 §8「跨 scope 共享安全」）。解析不了的 journal/snapshot 按
//! 「全部引用都活着」保守处理。

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use crate::orchestrate::ops::journal::{Event, EventKind, PruneScope, Snapshot};

/// 扫 root/blobs/，删掉不再被任何活引用指向的文件；返回删除数。
pub(super) fn purge_unreferenced_blobs(root: &Path) -> usize {
    let dir = root.join("blobs");
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    let mut blobs: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        // GC 与 blob 写入都在引擎线程里，没有并发写端；崩溃留下的 <hex>.tmp
        // 不在活引用集合里，随这一轮一起删掉。
        blobs.push((name, path));
    }
    if blobs.is_empty() {
        return 0;
    }

    let mut always: BTreeSet<String> = BTreeSet::new();
    let mut outputs: Vec<(String, String, String, Option<u64>)> = Vec::new();
    let mut pruned: BTreeSet<(String, String, Option<u64>)> = BTreeSet::new();
    let mut pruned_runs: BTreeSet<String> = BTreeSet::new();

    let Ok(files) = fs::read_dir(root) else {
        // 连目录都读不到：不删任何东西。
        return 0;
    };
    for entry in files.flatten() {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.contains(".snapshot.") && name.ends_with(".json") {
            read_snapshot(&path, &mut always, &mut outputs);
            continue;
        }
        if name.ends_with(".json") {
            // run 记录是派生投影；它里面的 refs 一律按活引用处理。
            if let Ok(bytes) = fs::read(&path) {
                for hex in blob_refs(&bytes) {
                    always.insert(hex);
                }
            }
            continue;
        }
        if !name.ends_with(".jsonl") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let mut parsed = Vec::with_capacity(lines.len());
        let mut corrupt = false;
        for (index, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Event>(line) {
                Ok(event) => parsed.push(event),
                // 尾部的半行是崩溃现场的常态：读取器也按截断处理。
                Err(_) if index + 1 == lines.len() => {}
                Err(_) => {
                    corrupt = true;
                    break;
                }
            }
        }
        if corrupt {
            for hex in blob_refs(text.as_bytes()) {
                always.insert(hex);
            }
            continue;
        }
        for event in parsed {
            match &event.kind {
                EventKind::OutputPruned {
                    scope, step, item, ..
                } => match scope {
                    PruneScope::Item => {
                        if let Some(index) = item {
                            pruned.insert((event.run.clone(), step.clone(), Some(*index)));
                        }
                    }
                    PruneScope::Step => {
                        pruned.insert((event.run.clone(), step.clone(), None));
                    }
                    PruneScope::Run => {
                        pruned_runs.insert(event.run.clone());
                    }
                },
                _ => collect_event_refs(&event.kind, &event.run, &mut always, &mut outputs),
            }
        }
    }

    let mut alive: BTreeSet<String> = always;
    for (hex, run, step, item) in outputs {
        if pruned_runs.contains(&run) || pruned.contains(&(run, step, item)) {
            continue;
        }
        alive.insert(hex);
    }
    let mut removed = 0;
    for (name, path) in blobs {
        if !alive.contains(&name) {
            removed += usize::from(fs::remove_file(path).is_ok());
        }
    }
    removed
}

/// 一条事件里的引用；只有 output 会被 prune 影响。
fn collect_event_refs(
    kind: &EventKind,
    run: &str,
    always: &mut BTreeSet<String>,
    outputs: &mut Vec<(String, String, String, Option<u64>)>,
) {
    fn put(always: &mut BTreeSet<String>, id: Option<&String>) {
        if let Some(hex) = id.and_then(|id| hex_of(id)) {
            always.insert(hex);
        }
    }
    match kind {
        EventKind::RunQueued {
            input,
            revision,
            binding,
            ..
        } => {
            put(always, input.as_ref());
            put(always, revision.as_ref());
            put(always, binding.as_ref());
        }
        EventKind::StepDispatched {
            input, revision, ..
        } => {
            put(always, input.as_ref());
            put(always, revision.as_ref());
        }
        EventKind::StepCompleted {
            step, item, output, ..
        }
        | EventKind::StepSettled {
            step, item, output, ..
        }
        | EventKind::StepRecoveryDecided {
            step, item, output, ..
        } => {
            if let Some(hex) = output.as_ref().and_then(|id| hex_of(id)) {
                outputs.push((hex, run.to_string(), step.clone(), *item));
            }
        }
        EventKind::NotificationQueued { input, .. } => put(always, input.as_ref()),
        _ => {}
    }
}

fn read_snapshot(
    path: &Path,
    always: &mut BTreeSet<String>,
    outputs: &mut Vec<(String, String, String, Option<u64>)>,
) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    let Ok(snapshot) = serde_json::from_slice::<Snapshot>(&bytes) else {
        for hex in blob_refs(&bytes) {
            always.insert(hex);
        }
        return;
    };
    let run = &snapshot.run;
    let state = &snapshot.state;
    if let Some(queued) = state.get("queued") {
        for key in ["input", "binding"] {
            if let Some(hex) = queued
                .get(key)
                .and_then(|value| value.as_str())
                .and_then(hex_of)
            {
                always.insert(hex);
            }
        }
    }
    if let Some(record) = state.get("record") {
        if let Ok(record) =
            serde_json::from_value::<crate::orchestrate::model::RunRecord>(record.clone())
        {
            if let Some(hex) = record.input_blob.as_deref().and_then(hex_of) {
                always.insert(hex);
            }
        }
    }
    if let Some(inputs) = state.get("inputs").and_then(serde_json::Value::as_object) {
        for blob in inputs.values() {
            if let Some(hex) = blob.as_str().and_then(hex_of) {
                always.insert(hex);
            }
        }
    }
    if let Some(outputs_) = state.get("outputs").and_then(serde_json::Value::as_object) {
        for (step, blob) in outputs_ {
            if let Some(hex) = blob.as_str().and_then(hex_of) {
                outputs.push((hex, run.clone(), step.clone(), None));
            }
        }
    }
    if let Some(loops) = state.get("loops").and_then(serde_json::Value::as_object) {
        for (step, loop_state) in loops {
            let Some(blobs) = loop_state
                .get("blobs")
                .and_then(serde_json::Value::as_object)
            else {
                continue;
            };
            for (index, blob) in blobs {
                let Ok(index) = index.parse::<u64>() else {
                    continue;
                };
                if let Some(hex) = blob.as_str().and_then(hex_of) {
                    outputs.push((hex, run.clone(), step.clone(), Some(index)));
                }
            }
        }
    }
}

fn hex_of(id: &str) -> Option<String> {
    let hex = id.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| hex.to_string())
}

/// 从一段文本里扫出所有 sha256:<64 hex> 引用（保守兜底用）。
fn blob_refs(bytes: &[u8]) -> Vec<String> {
    const PREFIX: &[u8] = b"sha256:";
    let mut refs = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut at = 0;
    while let Some(found) = bytes[at..]
        .windows(PREFIX.len())
        .position(|window| window == PREFIX)
    {
        let start = at + found + PREFIX.len();
        let end = start + 64;
        if end <= bytes.len() {
            let hex = &bytes[start..end];
            if hex.iter().all(u8::is_ascii_hexdigit) {
                if let Ok(text) = std::str::from_utf8(hex) {
                    if seen.insert(text.to_string()) {
                        refs.push(text.to_string());
                    }
                }
            }
        }
        at = start;
    }
    refs
}
