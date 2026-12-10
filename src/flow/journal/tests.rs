//! journal 移植后的行为测试（#720）：append/read、重开、compact、截断与失败路径。

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;

use serde_json::json;

use super::*;
use crate::flow::event::{
    BlobRef, EventKind, NodeStarted, NodeSucceeded, OutputPruned, PruneScope, RunQueued,
    RunSucceeded,
};
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;

fn paused() -> JournalConfig {
    JournalConfig {
        fsync: FsyncMode::Tick,
        limit: JournalLimit {
            max_events: 0,
            max_bytes: 0,
            on_exceed: OnExceed::Pause,
        },
        ..JournalConfig::default()
    }
}

fn compacting(max_events: u64) -> JournalConfig {
    JournalConfig {
        fsync: FsyncMode::Tick,
        limit: JournalLimit {
            max_events,
            max_bytes: 0,
            on_exceed: OnExceed::Compact,
        },
        ..JournalConfig::default()
    }
}

fn queued() -> EventKind {
    EventKind::RunQueued(RunQueued {
        flow: "demo".into(),
        version: "1.0.0".into(),
        input: Some(json!({"x": 1})),
        params: None,
        trigger: None,
        bindings: None,
        parent: None,
    })
}

fn started() -> EventKind {
    EventKind::RunStarted
}

fn node_started(node: &str) -> EventKind {
    EventKind::NodeStarted(NodeStarted {
        node: node.into(),
        attempt: 1,
        admission: None,
        input: None,
        input_blob: None,
        input_preview: None,
        frame: None,
        frame_blob: None,
        frame_preview: None,
    })
}

fn node_succeeded(node: &str) -> EventKind {
    EventKind::NodeSucceeded(NodeSucceeded {
        node: node.into(),
        attempt: 1,
        output: Some(json!({"ok": true})),
        blob: None,
        preview: None,
        cached: false,
    })
}

fn succeeded() -> EventKind {
    EventKind::RunSucceeded(RunSucceeded {
        output: Some(json!({"done": true})),
        blob: None,
        preview: None,
        partial: false,
    })
}

#[test]
fn events_round_trip_and_survive_a_reopen() {
    let dir = TempDir::new();
    {
        let store = JournalStore::new(&dir.0, paused());
        let mut writer = store.writer("r-1").expect("writer");
        writer.append(queued(), AT).expect("append");
        writer.append(started(), AT).expect("append");
        writer.append(node_started("fetch"), AT).expect("append");
        writer.commit().expect("commit");
    }

    let store = JournalStore::new(&dir.0, paused());
    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 3);
    assert_eq!(read.events[0].seq, 1);
    assert_eq!(read.events[0].run_id, "r-1");
    assert_eq!(read.events[2].seq, 3);
    assert!(read.gap.is_none());
    assert!(read.snapshot.is_none());
    assert_eq!(read.next_seq, 4);
}

#[test]
fn a_compacted_journal_keeps_a_snapshot_and_a_truncation_marker() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, compacting(2));
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.append(started(), AT).expect("append");
    writer.append(node_started("fetch"), AT).expect("append");

    let state = json!({"status": "running", "nodes": {"fetch": "started"}});
    let (boundary, truncated) = writer.boundary(Some(&state), AT).expect("boundary");
    assert!(matches!(boundary, Boundary::Compacted { .. }));
    // 切段事件必须随结果返回：视图观察者要靠它把 seq 跟到切段之后。
    let truncated = truncated.expect("truncated event");
    assert!(matches!(truncated.kind, EventKind::JournalTruncated(_)));

    writer.append(node_succeeded("fetch"), AT).expect("append");
    writer.append(succeeded(), AT).expect("append");
    writer.commit().expect("commit");

    let read = store.read("r-1").expect("read");
    let snapshot = read.snapshot.expect("snapshot");
    assert_eq!(snapshot.state, state);
    assert!(read
        .truncations
        .iter()
        .any(|truncation| truncation.to == snapshot.seq));
    assert!(read.events.iter().all(|event| event.seq > snapshot.seq));
    assert!(read
        .events
        .iter()
        .any(|event| event.seq == read.next_seq - 1));
    assert!(read.gap.is_none());
}

#[test]
fn append_after_reopen_continues_the_sequence() {
    let dir = TempDir::new();
    {
        let store = JournalStore::new(&dir.0, paused());
        let mut writer = store.writer("r-1").expect("writer");
        writer.append(queued(), AT).expect("append");
        writer.commit().expect("commit");
    }
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    let event = writer.append(started(), AT).expect("append");
    writer.commit().expect("commit");
    assert_eq!(event.seq, 2);
    assert_eq!(event.kind, EventKind::RunStarted);

    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 2);
    assert_eq!(read.events[1].kind, EventKind::RunStarted);
}

#[test]
fn unsafe_run_ids_are_rejected() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    assert!(matches!(
        store.writer("../escape"),
        Err(Error::InvalidRunId(_))
    ));
    assert!(matches!(store.writer(""), Err(Error::InvalidRunId(_))));
}

fn segment_file(dir: &TempDir, run: &str, first_seq: u64) -> std::path::PathBuf {
    dir.0.join(format!("{run}.journal.{first_seq}.jsonl"))
}

fn big_queued() -> EventKind {
    EventKind::RunQueued(RunQueued {
        flow: "demo".into(),
        version: "1.0.0".into(),
        input: Some(json!("x".repeat(70 * 1024))),
        params: None,
        trigger: None,
        bindings: None,
        parent: None,
    })
}

#[test]
fn an_oversized_event_is_rejected() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    let error = writer.append(big_queued(), AT).expect_err("too large");
    assert!(matches!(error, Error::EventTooLarge { .. }));
}

/// #792：单条事件上限是 run 创建时写进 meta 的配置，调高后 1 MB 级节点
/// 输出可以落盘；重开时配置变了也以 meta 为准。
#[test]
fn the_event_size_cap_is_fixed_by_the_run_configuration() {
    let dir = TempDir::new();
    let config = JournalConfig {
        fsync: FsyncMode::Tick,
        limit: JournalLimit {
            max_events: 0,
            max_bytes: 0,
            on_exceed: OnExceed::Pause,
        },
        max_event_bytes: 2 * 1024 * 1024,
        ..JournalConfig::default()
    };
    let text = "x".repeat(1024 * 1024);
    let kind = || {
        EventKind::RunQueued(RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: Some(json!(text.clone())),
            params: None,
            trigger: None,
            bindings: None,
            parent: None,
        })
    };

    let store = JournalStore::new(&dir.0, config);
    let mut writer = store.writer("r-2").expect("writer");
    writer.append(kind(), AT).expect("large event fits");
    writer.commit().expect("commit");
    drop(writer);

    let read = store.read("r-2").expect("read");
    assert_eq!(read.events.len(), 1);
    assert_eq!(read.events[0].kind, kind());

    // 原配置只有 64 KiB：meta 记住的上限仍然生效，不按调用方的新配置。
    let reopened = JournalStore::new(&dir.0, JournalConfig::default());
    let mut writer = reopened.writer("r-2").expect("reopen");
    writer.append(kind(), AT).expect("meta bound still applies");
    writer.commit().expect("commit");
}

#[test]
fn a_corrupt_segment_line_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.commit().expect("commit");
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(segment_file(&dir, "r-1", 1))
        .expect("open");
    file.write_all(b"{not json}\n").expect("write");
    drop(file);
    let error = store.read("r-1").expect_err("corrupt");
    assert!(matches!(error, Error::Corrupt { .. }));
}

#[test]
fn a_broken_meta_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.commit().expect("commit");
    fs::write(dir.0.join("r-1.journal.meta"), b"not json").expect("write meta");
    let error = store.read("r-1").expect_err("meta");
    assert!(matches!(error, Error::Meta { .. }));
}

#[test]
fn an_event_of_another_run_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.commit().expect("commit");
    let path = segment_file(&dir, "r-1", 1);
    let text = fs::read_to_string(&path).expect("read");
    fs::write(
        &path,
        text.replace("\"run_id\":\"r-1\"", "\"run_id\":\"r-2\""),
    )
    .expect("write");
    let error = store.read("r-1").expect_err("mismatch");
    assert!(matches!(error, Error::RunMismatch { .. }));
}

#[test]
fn a_sequence_gap_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.append(started(), AT).expect("append");
    writer.commit().expect("commit");
    let path = segment_file(&dir, "r-1", 1);
    let text = fs::read_to_string(&path).expect("read");
    fs::write(&path, text.replacen("\"seq\":2", "\"seq\":5", 1)).expect("write");
    let read = store.read("r-1").expect("read");
    assert_eq!(read.gap.map(|gap| (gap.from, gap.to)), Some((2, 4)));
}

#[test]
fn blobs_are_content_addressed_and_removed_with_the_run() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let first = store.put_blob("r-1", b"{\"ok\":true}").expect("put blob");
    let second = store.put_blob("r-1", b"{\"ok\":true}").expect("put blob");
    assert_eq!(first, second, "同一内容只有一份");
    let hex = first.strip_prefix("sha256:").expect("ref");
    assert_eq!(hex.len(), 64);
    assert!(hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let files = fs::read_dir(dir.0.join("r-1").join("blobs"))
        .expect("blob dir")
        .count();
    assert_eq!(files, 1, "重复写入不产生第二份文件");

    assert_eq!(
        store.read_blob("r-1", &first).expect("read"),
        b"{\"ok\":true}"
    );
    let value = store
        .read_blob_value(
            "r-1",
            &BlobRef {
                id: first.clone(),
                bytes: 11,
            },
        )
        .expect("value");
    assert_eq!(value, json!({"ok": true}));

    // 读端先校验形状：run id 与 blob id 都不能穿越路径，缺失/截断都 fail closed。
    assert!(matches!(
        store.read_blob("../escape", &first),
        Err(Error::InvalidRunId(_))
    ));
    assert!(matches!(
        store.read_blob("r-1", "../../etc/passwd"),
        Err(Error::InvalidBlobId(_))
    ));
    assert!(matches!(
        store.read_blob("r-2", &first),
        Err(Error::NoBlob { .. })
    ));
    assert!(matches!(
        store.read_blob_value(
            "r-1",
            &BlobRef {
                id: first.clone(),
                bytes: 999,
            },
        ),
        Err(Error::Blob { .. })
    ));

    // 删除 run 连带 blob 目录，不留孤儿。
    assert!(store.remove("r-1").expect("remove"));
    assert!(!dir.0.join("r-1").exists(), "run 目录应被清掉");
    assert!(matches!(
        store.read_blob("r-1", &first),
        Err(Error::NoBlob { .. })
    ));
}

/// #798：启动清扫只删「没有 journal 文件」的 run 目录（旧删除顺序/掉电留下
/// 的 blob 孤儿）；有 journal 的、正在活动的 run 都保留。
#[test]
fn orphan_run_dirs_without_a_journal_are_swept_on_startup() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    // 正常 run：journal + blob 都在，不能被清扫。
    let mut writer = store.writer("r-live").expect("writer");
    writer.append(queued(), AT).expect("queued");
    writer.commit().expect("commit");
    let blob = store.put_blob("r-live", b"{\"ok\":1}").expect("blob");
    // 孤儿：只剩 blob 目录，没有 meta/snapshot/segment。
    store
        .put_blob("r-orphan", b"{\"ok\":2}")
        .expect("orphan blob");
    // 活动 run：即使暂时没有 journal 文件也不碰。
    store
        .put_blob("r-active", b"{\"ok\":3}")
        .expect("active blob");

    let active: BTreeSet<String> = ["r-active".to_string()].into_iter().collect();
    let swept = store.sweep_orphan_run_dirs(&active);
    assert_eq!(swept, vec!["r-orphan".to_string()]);
    assert!(!dir.0.join("r-orphan").exists(), "孤儿目录应被清掉");
    assert!(dir.0.join("r-active").is_dir(), "active run 不能误删");
    assert!(dir.0.join("r-live").is_dir(), "有 journal 的 run 不能误删");
    assert_eq!(
        store.read_blob("r-live", &blob).expect("read"),
        b"{\"ok\":1}"
    );
}

/// #801：blob GC 按 owner 判定。同一 digest 被两个节点引用时 prune 一个不能
/// 误删；只有最后一个 owner 也没了才回收，再扫一次是空操作。
#[test]
fn gc_removes_a_blob_only_after_its_last_owner_is_pruned() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("queued");
    writer.commit().expect("commit");
    let bytes = b"{\"text\":\"shared\"}".to_vec();
    let id = store.put_blob("r-1", &bytes).expect("blob");
    let shared = BlobRef {
        id: id.clone(),
        bytes: bytes.len(),
    };
    for node in ["a", "b"] {
        writer.append(node_started(node), AT).expect("started");
        writer
            .append(
                EventKind::NodeSucceeded(NodeSucceeded {
                    node: node.into(),
                    attempt: 1,
                    output: None,
                    blob: Some(shared.clone()),
                    preview: Some("{\"text\":\"sh…".into()),
                    cached: false,
                }),
                AT,
            )
            .expect("succeeded");
    }
    writer.commit().expect("commit");
    assert_eq!(
        store.gc_run_blobs("r-1").expect("gc"),
        0,
        "两个 owner 都活着"
    );

    writer
        .append(
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::Step,
                node: "a".into(),
                item: None,
                blob: Some(shared.clone()),
                reason: "step_output".into(),
            }),
            AT,
        )
        .expect("prune a");
    writer.commit().expect("commit");
    assert_eq!(
        store.gc_run_blobs("r-1").expect("gc"),
        0,
        "b 还引用同一 digest"
    );
    assert_eq!(store.read_blob("r-1", &id).expect("still readable"), bytes);

    writer
        .append(
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::Step,
                node: "b".into(),
                item: None,
                blob: Some(shared),
                reason: "step_output".into(),
            }),
            AT,
        )
        .expect("prune b");
    writer.commit().expect("commit");
    assert_eq!(
        store.gc_run_blobs("r-1").expect("gc"),
        1,
        "最后一个 owner 没了"
    );
    assert!(matches!(
        store.read_blob("r-1", &id),
        Err(Error::NoBlob { .. })
    ));
    assert_eq!(store.gc_run_blobs("r-1").expect("gc"), 0, "再扫一次不动");
}

/// #801：run 最终输出引用同一 digest 时，node 引用被 prune 也不能删文件。
#[test]
fn gc_keeps_a_digest_referenced_by_the_run_output() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("queued");
    writer.commit().expect("commit");
    let bytes = b"{\"ok\":\"run-output\"}".to_vec();
    let id = store.put_blob("r-1", &bytes).expect("blob");
    let shared = BlobRef {
        id: id.clone(),
        bytes: bytes.len(),
    };
    writer.append(node_started("a"), AT).expect("started");
    writer
        .append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "a".into(),
                attempt: 1,
                output: None,
                blob: Some(shared.clone()),
                preview: None,
                cached: false,
            }),
            AT,
        )
        .expect("succeeded");
    writer
        .append(
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: Some(shared.clone()),
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("run succeeded");
    writer
        .append(
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::Step,
                node: "a".into(),
                item: None,
                blob: Some(shared),
                reason: "step_output".into(),
            }),
            AT,
        )
        .expect("prune");
    writer.commit().expect("commit");
    assert_eq!(store.gc_run_blobs("r-1").expect("gc"), 0);
    assert_eq!(store.read_blob("r-1", &id).expect("run output ref"), bytes);
}

fn snapshot_doc() -> crate::flow::doc::FlowDoc {
    crate::flow::validate::parse(json!({
        "ir": "flow/2.0",
        "id": "demo",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": [{"id": "v", "kind": "value", "out": {"n": 1}}], "edges": []}
    }))
    .expect("doc")
}

/// 文档快照（#820）：按 `<run>.flow.json` 落盘、读回原样；缺快照是
/// `Ok(None)`，损坏是 `Err`（fail closed），删除幂等。
#[test]
fn a_run_document_snapshot_round_trips_and_removes() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let doc = snapshot_doc();
    store.put_doc("r-1", &doc, None).expect("put doc");
    let path = std::path::Path::new(&dir.0).join("r-1.flow.json");
    assert!(path.is_file(), "快照路径是 <journal-root>/<run>.flow.json");
    assert_eq!(store.get_doc("r-1").expect("读快照"), Some(doc.clone()));
    assert_eq!(store.get_doc("r-2").expect("缺失"), None);
    // 损坏必须报错：不能当成「没有快照」静默回退当前定义。
    fs::write(&path, b"{broken").expect("写坏快照");
    assert!(
        store.get_doc("r-1").is_err(),
        "损坏的文档快照必须 fail closed"
    );
    fs::remove_file(&path).expect("删坏快照");
    // `remove` 是归属删除：快照一起删，重复删除幂等。
    store.remove("r-1").expect("remove doc");
    assert_eq!(store.get_doc("r-1").expect("已删除"), None);
    assert!(!store.remove("r-1").expect("remove 幂等"));
    assert!(
        store.put_doc("../escape", &doc, None).is_err(),
        "非法 run id 不落盘"
    );
}

/// 子 run 的父旁注随快照写；`JournalStore::remove` 把快照与旁注算进归属删除，
/// delete/clear 不会留下它们。
#[test]
fn a_child_document_snapshot_and_parent_marker_belong_to_the_run() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    store
        .put_doc("r-1.s.1.demo", &snapshot_doc(), Some("r-1"))
        .expect("put child doc");
    assert_eq!(store.parent("r-1.s.1.demo").as_deref(), Some("r-1"));
    assert!(
        std::path::Path::new(&dir.0)
            .join("r-1.s.1.demo.parent")
            .is_file(),
        "父 run 旁注与快照同目录"
    );
    assert!(store.remove("r-1.s.1.demo").expect("remove run"));
    assert_eq!(store.get_doc("r-1.s.1.demo").expect("已删除"), None);
    assert_eq!(store.parent("r-1.s.1.demo"), None);
}

/// 启动清扫只删没有 journal 的快照/旁注（快照先于 journal 的崩溃残留）。
#[test]
fn sweeping_orphan_documents_keeps_runs_with_journals() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let doc = snapshot_doc();
    store
        .writer("r-1")
        .expect("journal")
        .commit()
        .expect("commit");
    store.put_doc("r-1", &doc, None).expect("有 journal 的快照");
    store
        .put_doc("r-2.s.1.demo", &doc, Some("r-2"))
        .expect("孤儿快照");
    assert_eq!(
        store.sweep_orphan_documents(),
        vec!["r-2.s.1.demo".to_string()]
    );
    assert!(store.get_doc("r-1").expect("读快照").is_some());
    assert_eq!(store.get_doc("r-2.s.1.demo").expect("已清扫"), None);
    assert_eq!(store.parent("r-2.s.1.demo"), None);
}
