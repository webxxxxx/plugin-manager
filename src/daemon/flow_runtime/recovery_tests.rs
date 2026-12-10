#![cfg(test)]
//! 恢复策略（#820）：只接根 run、子 run 交给父 run / 孤儿收口、显式父子关系。
//!
//! 子 run 被单独恢复会与父 run 的引擎双写同一份 journal；没有父 run 的
//! 子 run 又必须收口，否则永远 queued/running、`clear` 也清不掉。这里覆盖：
//! 新 journal（`run.queued.parent`）、旧 journal（无 parent 字段，按 id 前缀）、
//! compact 后只剩 `<run>.parent` 旁注三种父子来源，以及父已终态的孤儿。

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::{fail_after_pin, FlowRuntime, Hub, JournalStore, StartRequest, Wake};
use crate::flow::event::{EventKind, NodeStarted, RunQueued, RunSucceeded};
use crate::flow::journal::JournalConfig;
use crate::flow::run::{NodeState, RunStatus};
use crate::flow::runlog::RunLog;
use crate::flow::validate;
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::platform::settings::Settings;
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;

fn runtime(dir: &TempDir) -> (Arc<Config>, FlowRuntime) {
    let config = Arc::new(Config::with_paths(
        Settings::default(),
        None,
        Paths::under(dir.path()),
    ));
    let runtime = FlowRuntime::new(&config, Arc::new(Wake::new()), Arc::new(Hub::new()));
    (config, runtime)
}

fn store(config: &Config) -> JournalStore {
    JournalStore::new(
        &config.paths.flow_runs_dir(),
        JournalConfig::from_flow(&config.flow),
    )
}

fn root_doc() -> crate::flow::doc::FlowDoc {
    validate::parse(json!({
        "ir": "flow/2.0",
        "id": "demo",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": [{"id": "v", "kind": "value", "out": {"n": 1}}], "edges": []}
    }))
    .expect("doc")
}

fn queued(flow: &str, parent: Option<&str>) -> RunQueued {
    RunQueued {
        flow: flow.into(),
        version: "1.0.0".into(),
        input: None,
        params: None,
        trigger: None,
        bindings: None,
        parent: parent.map(str::to_string),
    }
}

/// 建一条还在 `queued` 的根 run，并把它的起跑快照冻好（恢复需要）。
fn queued_root(journal: &JournalStore, run: &str, doc: &crate::flow::doc::FlowDoc) {
    journal.put_doc(run, doc, None).expect("根 run 快照");
    RunLog::create(journal, run, queued("demo", None), AT)
        .expect("root journal")
        .commit()
        .expect("root queued");
}

fn wait_terminal(runtime: &FlowRuntime, run: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if runtime
            .view(run)
            .is_some_and(|view| view.status.is_terminal())
        {
            return;
        }
        assert!(Instant::now() < deadline, "run {run} 没有走到终态");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// #820：根 run 与子 run 一样**先冻结 `<run>.flow.json`，再写 journal**。
///
/// 用仅测试的失败注入停在「快照已冻结、journal 尚未创建」之间：快照必须在、
/// journal 必须还没建（顺序反过来时注入点之前就已经有 journal，这条会红）。
/// 进程级 `run_queued` 崩溃注入依赖 kill 时序，已由这条确定性单测取代。
#[test]
fn a_root_run_freezes_its_document_before_writing_the_journal() {
    let dir = TempDir::with_prefix("flow-pin-order");
    let (config, mut runtime) = runtime(&dir);
    let doc = root_doc();
    let request = StartRequest {
        flow: doc.id.clone(),
        version: None,
        input: None,
        params: None,
        bindings: json!({}),
        trigger: None,
    };
    fail_after_pin(true);
    let result = runtime.create_run(&doc, &json!({}), &request);
    fail_after_pin(false);
    assert!(result.is_err(), "注入后 create_run 必须失败");
    let journal = store(&config);
    let runs_dir = config.paths.flow_runs_dir();
    let docs: Vec<String> = std::fs::read_dir(&runs_dir)
        .expect("journal 根")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            Some(name)
        })
        .filter(|name| name.ends_with(".flow.json"))
        .collect();
    assert_eq!(docs.len(), 1, "只允许一条刚冻结的快照：{docs:?}");
    let run = docs[0].trim_end_matches(".flow.json");
    assert_eq!(
        journal.get_doc(run).expect("读快照").expect("快照").id,
        "demo"
    );
    assert!(
        journal.list_runs().is_empty(),
        "journal 不能先于快照存在：{:?}",
        journal.list_runs()
    );
    assert!(!runs_dir.join(format!("{run}.journal.meta")).exists());
}

/// 父 run 还活着：子 run 不单独起 worker、不追加事件，交给父 run 驱动。
#[test]
fn recovery_skips_child_runs_and_leaves_them_to_their_parent() {
    let dir = TempDir::with_prefix("flow-recovery");
    let (config, mut runtime) = runtime(&dir);
    let journal = store(&config);
    queued_root(&journal, "run-1", &root_doc());
    RunLog::create(
        &journal,
        "run-1.s.1.demo",
        queued("demo", Some("run-1")),
        AT,
    )
    .expect("child journal")
    .commit()
    .expect("child queued");

    runtime.recover();

    let child = runtime.view("run-1.s.1.demo").expect("child view");
    assert_eq!(child.status, RunStatus::Queued, "子 run 不恢复、不判死");
    assert_eq!(child.last_seq, 1, "子 run 的 journal 不能被恢复追加事件");
    assert!(
        !runtime.runs.contains_key("run-1.s.1.demo"),
        "子 run 不能起独立 worker"
    );
    assert!(runtime.runs.contains_key("run-1"), "根 run 要正常接回");
    wait_terminal(&runtime, "run-1");
    assert_eq!(
        runtime.view("run-1").expect("root").status,
        RunStatus::Succeeded
    );
    runtime.shutdown();
}

/// 本票之前的旧 journal 没有 `run.queued.parent`（serde 默认成 None）：仍按
/// run id 父前缀认出子 run，不能被当成根 run `fail_orphan(flow_missing)`。
#[test]
fn an_old_child_journal_without_parent_field_is_still_skipped() {
    let dir = TempDir::with_prefix("flow-recovery");
    let (config, mut runtime) = runtime(&dir);
    let journal = store(&config);
    queued_root(&journal, "run-1", &root_doc());
    // 旧 schema：parent 字段不存在（读出来是 None），也没有文档快照。
    RunLog::create(&journal, "run-1.s.1.demo", queued("demo", None), AT)
        .expect("child journal")
        .commit()
        .expect("child queued");

    runtime.recover();

    let child = runtime.view("run-1.s.1.demo").expect("child view");
    assert_eq!(
        child.status,
        RunStatus::Queued,
        "旧 journal 的子 run 也必须交给父 run，而不是 flow_missing"
    );
    assert_eq!(child.last_seq, 1);
    wait_terminal(&runtime, "run-1");
    runtime.shutdown();
}

/// 父 run 已终态：遗留子 run 落 `parent_gone`，不能永远 running。
///
/// 子 run 带有 in-flight 节点，`run.failed` 的投影会拒绝这种 run；收口必须先
/// 补 `run.resumed` + `node.failed`。
#[test]
fn a_child_of_a_terminal_parent_is_failed_parent_gone() {
    let dir = TempDir::with_prefix("flow-recovery");
    let (config, mut runtime) = runtime(&dir);
    let journal = store(&config);
    {
        let mut root =
            RunLog::create(&journal, "run-1", queued("demo", None), AT).expect("root journal");
        root.append(EventKind::RunStarted, AT)
            .expect("root started");
        root.append(
            EventKind::RunSucceeded(RunSucceeded {
                output: Some(json!({"n": 1})),
                blob: None,
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("root succeeded");
        root.commit().expect("root commit");
    }
    {
        let mut child = RunLog::create(
            &journal,
            "run-1.s.1.demo",
            queued("demo", Some("run-1")),
            AT,
        )
        .expect("child journal");
        child
            .append(EventKind::RunStarted, AT)
            .expect("child started");
        child
            .append(
                EventKind::NodeStarted(NodeStarted {
                    node: "slow".into(),
                    attempt: 1,
                    admission: None,
                    input: None,
                    input_blob: None,
                    input_preview: None,
                    frame: None,
                    frame_blob: None,
                    frame_preview: None,
                }),
                AT,
            )
            .expect("child in flight");
        child.commit().expect("child commit");
    }

    runtime.recover();

    let child = runtime.view("run-1.s.1.demo").expect("child view");
    assert_eq!(child.status, RunStatus::Failed, "孤儿子 run 必须收口");
    assert_eq!(child.error.as_ref().expect("error").class, "parent_gone");
    assert_eq!(child.nodes["slow"].state, NodeState::Failed);
    assert!(!runtime.runs.contains_key("run-1.s.1.demo"));
    runtime.shutdown();
}

/// compact 把 `run.queued` 折叠后，父子关系由 `<run>.parent` 旁注给出：父 run
/// 不存在时仍是孤儿（`parent_gone`），不能因为读不到 queued 就当成根 run 起线程。
#[test]
fn a_compacted_child_keeps_its_parent_relation_and_is_orphaned() {
    let dir = TempDir::with_prefix("flow-recovery");
    let (config, mut runtime) = runtime(&dir);
    let journal = store(&config);
    // 子 run 创建顺序与 `open_child_log` 一致：快照 + 父旁注先于 journal。
    journal
        .put_doc("ghost.s.1.demo", &root_doc(), Some("ghost"))
        .expect("child doc + parent marker");
    {
        let mut child = RunLog::create(
            &journal,
            "ghost.s.1.demo",
            queued("demo", Some("ghost")),
            AT,
        )
        .expect("child journal");
        child.commit().expect("child queued");
        child.compact(AT).expect("compact child journal");
    }
    // compact 之后事件里没有 `run.queued`，只剩快照 + `<run>.parent` 旁注。
    assert!(journal
        .read("ghost.s.1.demo")
        .expect("read")
        .events
        .iter()
        .all(|event| !matches!(event.kind, EventKind::RunQueued(_))));

    runtime.recover();

    let child = runtime.view("ghost.s.1.demo").expect("child view");
    assert_eq!(child.status, RunStatus::Failed);
    assert_eq!(child.error.as_ref().expect("error").class, "parent_gone");
    assert!(!runtime.runs.contains_key("ghost.s.1.demo"));
    runtime.shutdown();
}
