//! 仓库样例 flow 的集成测试（#792）：聚合（含崩溃恢复）与尾递归斐波那契。
//!
//! 样例定义用 `include_str!` 直接读 `samples/flows/`，测的就是仓库里那份文件；
//! 每个等待点都盯一个可观察状态（journal 投影出来的 `status` / `pause_reason` /
//! `wait_id` / 节点 `state`），不用固定 sleep 撞时序。
#![cfg(feature = "flow")]

use super::*;

const AGGREGATE: &str = include_str!("../../samples/flows/aggregate.flow.json");
const AGGREGATE_PART: &str = include_str!("../../samples/flows/aggregate-part.flow.json");
const FIB: &str = include_str!("../../samples/flows/fib.flow.json");

/// 数字文件：131072 行、每行 7 位数字 + 换行，恰好 1,048,576 字节（1 MiB）。
/// 样例的 `numbers` 节点按 200000 字节一块循环读，正好 6 块（5×200000 + 48576）。
const LINES: u64 = 131_072;
const LINE_STRIDE: u64 = 7_919;
const LINE_MODULUS: u64 = 1_000_000;
const TEXT_BYTES: u64 = LINES * 8;
const CHUNK_BYTES: u64 = 200_000;
const CHUNK_ROUNDS: u64 = TEXT_BYTES.div_ceil(CHUNK_BYTES);

fn numbers_text() -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(1024 * 1024);
    for line in 0..LINES {
        let value = (line * LINE_STRIDE) % LINE_MODULUS;
        writeln!(&mut text, "{value:07}").expect("write numbers");
    }
    assert_eq!(text.len(), TEXT_BYTES as usize, "样例文件必须恰好 1 MiB");
    text
}

/// 期望和直接从生成的文本算，和样例文件是同一份输入。
fn numbers_sum() -> i64 {
    numbers_text()
        .lines()
        .map(|line| line.parse::<i64>().expect("数字行"))
        .sum()
}

/// `total` 的期望：sum + serial + 5050 + 10 + 1000 + signal。
fn view_output(view: &Value) -> Value {
    if let Some(preview) = view["preview"].as_str() {
        if let Ok(value) = serde_json::from_str(preview) {
            return value;
        }
    }
    view["output"].clone()
}

fn aggregate_output(sum: i64, signal: i64) -> Value {
    json!({
        "sum": sum,
        "serial": sum + 1,
        "loop": 5050,
        "bonus": 10,
        "gate": 1000,
        "signal": signal,
        "total": sum + (sum + 1) + 5050 + 10 + 1000 + signal,
    })
}

fn file_bindings() -> Value {
    json!({
        "file.read@0": {"provider": "file"},
        "file.list@0": {"provider": "file"},
    })
}

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json body")
}

fn put_definition(address: &str, id: &str, definition: &str) -> Response {
    request(
        address,
        "PUT",
        &format!("/api/v1/flows/{id}/definition"),
        "application/json",
        definition.as_bytes(),
    )
}

fn start_run(address: &str, flow: &str, bindings: Value, input: Value) -> Response {
    request(
        address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({"flow": flow, "bindings": bindings, "input": input})),
    )
}

fn run_record(address: &str, run: &str) -> Value {
    request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body
}

/// 一个节点/run 的输出行必须走 blob 投影：不内联完整值，只留引用 + preview。
fn assert_projected(row: &Value, what: &str) {
    assert!(
        row.get("output").is_none() || row["output"].is_null(),
        "{what} 不应内联完整输出：{row}"
    );
    let blob = row
        .get("blob")
        .unwrap_or_else(|| panic!("{what} 缺 blob 引用：{row}"));
    assert!(
        blob["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("sha256:") && id.len() == 7 + 64),
        "{what} 的 blob id 不是 sha256 引用：{blob}"
    );
    let preview = row["preview"]
        .as_str()
        .unwrap_or_else(|| panic!("{what} 缺 preview：{row}"));
    assert!(preview.len() <= 8 * 1024, "{what} 的 preview 超过 8 KiB");
    assert!(
        blob["bytes"].as_u64().unwrap_or(0) > preview.len() as u64,
        "{what} 的完整值应比 preview 长：{blob} / {}",
        preview.len()
    );
}

/// 读一个输出行的完整值：有 blob 引用就 GET `/runs/{id}/blobs/{digest}`，
/// 否则用内联的 `output`。
fn read_output(address: &str, run: &str, row: &Value) -> Value {
    let Some(blob) = row.get("blob") else {
        return row.get("output").cloned().unwrap_or(Value::Null);
    };
    let id = blob["id"].as_str().expect("blob id");
    let digest = id.strip_prefix("sha256:").unwrap_or(id);
    let reply = request(
        address,
        "GET",
        &format!("/api/v1/runs/{run}/blobs/{digest}"),
        "",
        b"",
    );
    assert_eq!(reply.status, 200, "blob {id}: {}", reply.body);
    reply.body
}

/// 循环读的 6 块 read/append 各只派发一次；`what` 说明是哪份视图。
fn assert_chunk_attempts(view: &Value, what: &str) {
    for round in 1..=CHUNK_ROUNDS {
        for stage in ["read", "append"] {
            let event = format!("numbers#{round}/{stage}");
            assert_eq!(
                view["nodes"][&event]["attempts"], 1,
                "{what}: {event} attempts"
            );
        }
    }
}

/// `kill()` 之后必须有界 reap；daemon 卡住时把日志带出来，而不是无上限挂住。
fn kill_daemon(sandbox: &mut Sandbox) {
    sandbox
        .daemon
        .as_mut()
        .expect("daemon")
        .kill()
        .expect("kill daemon");
    let mut child = sandbox.daemon.take().expect("daemon");
    super::support::wait_for_exit(&mut child, "killed daemon", Duration::from_secs(10))
        .unwrap_or_else(|error| panic!("{error}\n{}", sandbox.daemon_log()));
}

/// 等一条 run 到达某状态；返回最后一次读到的记录。
fn wait_for_status(sandbox: &Sandbox, address: &str, run: &str, want: &str) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never reached {want}"),
        Duration::from_secs(60),
        || {
            *last.borrow_mut() = run_record(address, run);
            last.borrow()["status"] == want
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

/// 等 `paused(reason)`；`signal` 给定时还要求暂停信号名一致（wait 节点）。
fn wait_for_pause(
    sandbox: &Sandbox,
    address: &str,
    run: &str,
    reason: &str,
    signal: Option<&str>,
) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never paused with {reason}"),
        Duration::from_secs(60),
        || {
            *last.borrow_mut() = run_record(address, run);
            let record = last.borrow();
            record["status"] == "paused"
                && record["pause_reason"] == reason
                && signal.is_none_or(|signal| record["signal"] == signal)
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

fn wait_id_of(record: &Value) -> String {
    record["wait_id"]
        .as_str()
        .unwrap_or_else(|| panic!("paused run has no wait_id: {record}"))
        .to_string()
}

fn submit(address: &str, run: &str, wait_id: &str, values: Value) -> Response {
    request(
        address,
        "POST",
        &format!("/api/v1/runs/{run}/submit"),
        "application/json",
        &body(&json!({"wait_id": wait_id, "values": values})),
    )
}

fn signal(address: &str, run: &str, wait_id: &str, payload: Option<Value>) -> Response {
    let mut request_body = json!({"wait_id": wait_id});
    if let Some(payload) = payload {
        request_body["payload"] = payload;
    }
    request(
        address,
        "POST",
        &format!("/api/v1/runs/{run}/signal"),
        "application/json",
        &body(&request_body),
    )
}

/// 写一个自定义 daemon 配置：`bind` 交给 conf（`start_daemon_with_conf` 不设
/// `SVCD_BIND`），其余行由测试给。
fn write_conf(sandbox: &Sandbox, name: &str, extra: &str) -> std::path::PathBuf {
    let conf = sandbox.config.join(name);
    fs::write(&conf, format!("bind = 127.0.0.1:0\n{extra}")).expect("write conf");
    conf
}

/// 样例固定用 server 档和 2 GiB 内存预算：档位会夹取 `flow_eval_*` 与
/// journal 上限，不钉住档位就会随宿主内存变化。
const SAMPLE_PROFILE: &str = "profile = server\nmem_budget_bytes = 2147483648\n";

/// 固定 server 档（见 [`SAMPLE_PROFILE`]）。1 MiB 节点输出走输出 blob 投影
/// （#798），事件里只有 8 KiB preview + `sha256:` 引用，所以不用再调高
/// `flow_journal_max_event_bytes`。
fn write_sample_conf(sandbox: &Sandbox) -> std::path::PathBuf {
    write_conf(sandbox, "flow-sample.conf", SAMPLE_PROFILE)
}

/// aggregate 走完全程需要的求值上限；journal 单事件上限保持默认。
fn write_limits_conf(sandbox: &Sandbox) -> std::path::PathBuf {
    write_conf(
        sandbox,
        "flow-eval-limits.conf",
        &format!(
            "{SAMPLE_PROFILE}flow_eval_max_ops = 5000000\n\
             flow_eval_max_collection_items = 200000\n"
        ),
    )
}

/// 同上，另把 loop item 输出全留：逐块读回 blob 验证 200000 字节窗口，不解析
/// 500 字符的 preview。默认 retention（failed）的 prune 口径由 gate 崩溃用例断言。
fn write_chunk_conf(sandbox: &Sandbox) -> std::path::PathBuf {
    write_conf(
        sandbox,
        "flow-chunk.conf",
        &format!(
            "{SAMPLE_PROFILE}flow_eval_max_ops = 5000000\n\
             flow_eval_max_collection_items = 200000\n\
             flow_retention_loop_items = all\n"
        ),
    )
}

fn put_aggregate_samples(address: &str) {
    // 先写子流：PUT 会在写入时按当前 catalog 校验 subflow 引用。
    assert_eq!(
        put_definition(address, "aggregate-part", AGGREGATE_PART).status,
        200,
        "aggregate-part definition"
    );
    assert_eq!(
        put_definition(address, "aggregate", AGGREGATE).status,
        200,
        "aggregate definition"
    );
}

fn write_numbers_file(sandbox: &Sandbox) {
    let dir = sandbox.data.join("flows").join("aggregate").join("data");
    fs::create_dir_all(&dir).expect("flow data dir");
    fs::write(dir.join("numbers.txt"), numbers_text()).expect("numbers file");
}

fn start_aggregate(address: &str) -> String {
    let started = start_run(address, "aggregate", file_bindings(), json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    started.body["run_id"].as_str().expect("run_id").to_string()
}

/// 驱动 aggregate 走完 human 与 wait：submit 批准 → signal 投递 `go`。
fn drive_aggregate_to_success(sandbox: &Sandbox, address: &str, run: &str) -> Value {
    let gate = wait_for_pause(sandbox, address, run, "wait_input", None);
    let gate_wait = wait_id_of(&gate);
    let submitted = submit(address, run, &gate_wait, json!({"approved": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);

    let wait = wait_for_pause(sandbox, address, run, "wait", Some("go"));
    let wait_id = wait_id_of(&wait);
    let signalled = signal(address, run, &wait_id, Some(json!({"amount": 7})));
    assert_eq!(signalled.status, 202, "{}", signalled.body);

    wait_for_status(sandbox, address, run, "succeeded")
}

#[test]
fn the_aggregate_sample_runs_with_the_configured_eval_limits() {
    let mut sandbox = Sandbox::new();
    // 这条用例要逐块读回 blob；保留 loop item 输出，避免解析 preview。
    let conf = write_chunk_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);
    let finished = drive_aggregate_to_success(&sandbox, &address, &run);
    assert_eq!(
        view_output(&finished),
        aggregate_output(numbers_sum(), 7),
        "{}",
        finished
    );

    // 递归 body 的帧事件确实存在：iterate 第 100 轮的 step 只派发一次。
    for round in [1, 50, 100] {
        let event = format!("loop#{round}/step");
        assert_eq!(
            finished["nodes"][&event]["state"], "succeeded",
            "{event} missing: {finished}"
        );
        assert_eq!(finished["nodes"][&event]["attempts"], 1, "{event}");
    }
    // 循环读：1 MiB 按 200000 字节切成 6 块；每轮读后 sleep 1s（nap 是崩溃
    // 恢复要观察的暂停点）。retention=all 让每块输出仍可读，直接验证窗口。
    for round in 1..=CHUNK_ROUNDS {
        let read = format!("numbers#{round}/read");
        let row = &finished["nodes"][&read];
        assert_eq!(row["state"], "succeeded", "{read}");
        let nap = format!("numbers#{round}/nap");
        assert_eq!(finished["nodes"][&nap]["state"], "succeeded", "{nap}");
        let start = CHUNK_BYTES * (round - 1);
        let end = (start + CHUNK_BYTES).min(TEXT_BYTES);
        let value = read_output(&address, &run, row);
        assert_eq!(value["offset"], start, "{read}");
        assert_eq!(value["bytes"], end - start, "{read}");
        assert_eq!(value["next_offset"], end, "{read}");
        assert_eq!(value["eof"], json!(round == CHUNK_ROUNDS), "{read}");
        assert_eq!(
            value["text"].as_str().map(str::len),
            Some((end - start) as usize),
            "{read}"
        );
    }
    assert_chunk_attempts(&finished, "happy path");
    assert_eq!(finished["nodes"]["numbers"]["state"], "succeeded");

    // 串行 region 与 subflow 各结算一次。
    assert_eq!(finished["nodes"]["serial"]["state"], "succeeded");
    assert_eq!(finished["nodes"]["part"]["state"], "succeeded");
    assert_eq!(finished["nodes"]["list"]["attempts"], 1);
    assert_eq!(finished["nodes"]["sum"]["attempts"], 1);
    assert_eq!(finished["nodes"]["part"]["attempts"], 1);
    assert_eq!(finished["nodes"]["gate"]["attempts"], 1);

    // #798：1 MiB 文本（numbers 节点与包含它的 io region）只以 blob + preview
    // 出现在 run 视图里；view 整体必须装得下 1 MiB 本机管理帧。
    assert_projected(&finished["nodes"]["numbers"], "numbers 节点");
    assert_projected(&finished["nodes"]["io"], "io region");
    let numbers = read_output(&address, &run, &finished["nodes"]["numbers"]);
    assert_eq!(
        numbers["text"],
        json!(numbers_text()),
        "numbers 的 blob 应读回完整的 1 MiB 文本"
    );
    let io = read_output(&address, &run, &finished["nodes"]["io"]);
    assert_eq!(io["numbers"]["text"], json!(numbers_text()));
    // 小输出（求和结果）仍内联，不制造无意义的 blob。
    assert_eq!(view_output(&finished["nodes"]["sum"]), json!(numbers_sum()));
    assert!(finished["nodes"]["sum"]["blob"].is_null());
    let view_bytes = serde_json::to_vec(&finished).expect("run view").len();
    assert!(
        view_bytes < 1024 * 1024,
        "run 视图 {view_bytes} 字节，超过 1 MiB 本机管理帧"
    );
}

/// 信号请求省略 payload（控制台里直接点发送）时示例不能让 run 失败：`signal`
/// 记 0，因为 wait 节点的输出就是 payload（缺省为 null），total 用 `$if` 回退。
#[test]
fn the_aggregate_sample_tolerates_a_signal_without_payload() {
    let mut sandbox = Sandbox::new();
    let conf = write_limits_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);
    let gate = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let gate_wait = wait_id_of(&gate);
    let submitted = submit(&address, &run, &gate_wait, json!({"approved": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);

    let wait = wait_for_pause(&sandbox, &address, &run, "wait", Some("go"));
    // 下游 total 引用 `/nodes/pause/out/amount`（#828）：暂停视图带推导出的字段树。
    assert_eq!(wait["signal_schema"]["properties"]["amount"], json!({}));
    let signalled = signal(&address, &run, &wait_id_of(&wait), None);
    assert_eq!(signalled.status, 202, "{}", signalled.body);

    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        view_output(&finished),
        aggregate_output(numbers_sum(), 0),
        "{}",
        finished
    );
    assert_eq!(view_output(&finished["nodes"]["pause"]), Value::Null);
}

/// 显式 `{"amount": null}`：`$exists` 为真但值是 null，`$and` 里的 `$ne` 把它
/// 当缺失，回退 0，`$add` 不会在 null 上失败。
#[test]
fn the_aggregate_sample_tolerates_an_explicit_null_signal_field() {
    let mut sandbox = Sandbox::new();
    let conf = write_limits_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);
    let gate = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let gate_wait = wait_id_of(&gate);
    let submitted = submit(&address, &run, &gate_wait, json!({"approved": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);

    let wait = wait_for_pause(&sandbox, &address, &run, "wait", Some("go"));
    let signalled = signal(
        &address,
        &run,
        &wait_id_of(&wait),
        Some(json!({"amount": null})),
    );
    assert_eq!(signalled.status, 202, "{}", signalled.body);

    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        view_output(&finished),
        aggregate_output(numbers_sum(), 0),
        "{}",
        finished
    );
}

#[test]
fn a_failed_run_accepts_a_retry_from_the_failed_node() {
    let mut sandbox = Sandbox::new();
    let conf = write_sample_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);
    let failed = wait_for_status(&sandbox, &address, &run, "failed");
    assert_eq!(failed["nodes"]["sum"]["state"], "failed", "{failed}");

    let retried = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/retry"),
        "application/json",
        &body(&json!({"node": "sum"})),
    );
    assert_eq!(retried.status, 202, "{}", retried.body);
}

/// 默认求值上限（集合 1000 项）下，同一份样例必须明确失败：证明 daemon 真的把
/// 配置透传进了引擎，而不是继续用写死的常量。事件只有 preview + blob 引用，
/// 不必调高 journal 单事件上限。
#[test]
fn the_aggregate_sample_hits_the_default_collection_limit() {
    let mut sandbox = Sandbox::new();
    let conf = write_sample_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);
    let failed = wait_for_status(&sandbox, &address, &run, "failed");
    assert_eq!(failed["error"]["class"], "limit", "{failed}");
    // 失败点在顶层 sum：循环读的 6 块已拼完，sum 的 $split 才超集合上限。
    assert_eq!(failed["nodes"]["numbers"]["state"], "succeeded", "{failed}");
    assert_eq!(failed["nodes"]["sum"]["state"], "failed", "{failed}");
    let detail = failed["error"]["detail"]
        .as_str()
        .unwrap_or_else(|| panic!("failed run has no detail: {failed}"));
    assert!(detail.contains("超过 1000 项"), "{detail}");
}

/// pc 是默认档：用户显式写 `flow_eval_max_*` 后，1 MiB 文本按行聚合必须能
/// 跑通（#826：pc 上限 200k 项 / 5M 步，不再把 200000 夹成 10000）。
fn write_pc_eval_conf(sandbox: &Sandbox) -> std::path::PathBuf {
    write_conf(
        sandbox,
        "flow-pc-eval.conf",
        "profile = pc\n\
         mem_budget_bytes = 2147483648\n\
         flow_eval_max_ops = 5000000\n\
         flow_eval_max_collection_items = 200000\n",
    )
}

#[test]
fn the_aggregate_sample_runs_on_the_pc_profile_with_configured_limits() {
    let mut sandbox = Sandbox::new();
    let conf = write_pc_eval_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);
    let finished = drive_aggregate_to_success(&sandbox, &address, &run);
    assert_eq!(
        view_output(&finished),
        aggregate_output(numbers_sum(), 7),
        "{}",
        finished
    );
}

#[test]
fn a_killed_daemon_recovers_the_aggregate_at_the_human_gate() {
    let mut sandbox = Sandbox::new();
    let conf = write_limits_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);
    let gate = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let gate_wait = wait_id_of(&gate);

    // 硬杀：不给优雅退出的机会，全靠 journal + 文档快照恢复。
    kill_daemon(&mut sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();

    // 重启后仍是同一个 wait_input 暂停、同一个 wait_id；不重跑已结算的节点。
    let recovered = request_when_ready(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(recovered.status, 200, "{}", recovered.body);
    assert_eq!(recovered.body["status"], "paused");
    assert_eq!(recovered.body["pause_reason"], "wait_input");
    assert_eq!(recovered.body["wait_id"], json!(gate_wait));
    for node in ["list", "sum", "serial", "loop", "part", "gate"] {
        assert_eq!(
            recovered.body["nodes"][node]["attempts"], 1,
            "{node} attempts reset after recovery: {}",
            recovered.body
        );
    }
    // 循环读的 6 块都在进 gate 前结算；恢复后 read/append 不重派发。包装节点的
    // attempts 不锁具体次数：每轮 sleep 会让 recursion 重入，次数是实现细节。
    assert_chunk_attempts(&recovered.body, "gate recovered");
    // 重启后的投影仍只有 preview + 引用；blob 目录随 journal 一起恢复。
    assert_projected(&recovered.body["nodes"]["numbers"], "恢复后的 numbers 节点");

    let finished = drive_aggregate_to_success(&sandbox, &address, &run);
    assert_eq!(
        view_output(&finished),
        aggregate_output(numbers_sum(), 7),
        "{finished}"
    );
    // 恢复后继续走完，先前结算过的节点仍是一次 attempt；循环读的 6 块不重读。
    for node in ["list", "sum", "serial", "loop", "part", "gate"] {
        assert_eq!(finished["nodes"][node]["attempts"], 1, "{node}");
    }
    assert_chunk_attempts(&finished, "gate finished");
    // 默认 flow_retention_loop_items=failed：成功的 loop item 输出被释放。
    assert_eq!(
        finished["nodes"]["numbers#1/read"]["pruned"], true,
        "默认 retention 应 prune 成功 item"
    );
    // 恢复后下游拿到的是完整值：1 MiB 文本仍可按需读回。
    let numbers = read_output(&address, &run, &finished["nodes"]["numbers"]);
    assert_eq!(numbers["text"], json!(numbers_text()));
}

/// 循环读内部的崩溃窗口：第 2 块读完、进入 1s 的 `duration wait` 时硬杀。
/// 重启后已结算的 read/append 不重派发，循环从 journal 重放到第 3 块继续；
/// 最终聚合结果与不崩溃时一致。
#[test]
fn a_killed_daemon_resumes_the_chunked_read_loop() {
    let mut sandbox = Sandbox::new();
    let conf = write_limits_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    put_aggregate_samples(&address);
    write_numbers_file(&sandbox);

    let run = start_aggregate(&address);

    // 第 2 块 read 结算后进入 duration wait；1s 窗口足够宽，不用 sleep 撞时序。
    // 定时等待在接口上是「运行中 + `deadline_ms`」（#861）：journal 里仍是
    // `paused(wait)`，但控制台/接口不再把它报成暂停，否则一秒一轮的循环会在
    // 运行中与暂停之间反复跳。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "the second chunk never reached its 1s wait",
        Duration::from_secs(30),
        || {
            *last.borrow_mut() = run_record(&address, &run);
            let record = last.borrow();
            record["status"] == "running"
                && record["deadline_ms"].is_u64()
                && record["nodes"]["numbers#2/read"]["attempts"] == 1
        },
        || format!("last run: {}", last.borrow()),
    );

    // 循环还没结算，第 2 块的输出仍在：直接读 blob 验证 200000 字节窗口。
    let paused = last.into_inner();
    let second = read_output(&address, &run, &paused["nodes"]["numbers#2/read"]);
    assert_eq!(second["offset"], CHUNK_BYTES);
    assert_eq!(second["bytes"], CHUNK_BYTES);
    assert_eq!(second["next_offset"], CHUNK_BYTES * 2);
    assert_eq!(second["eof"], false);

    kill_daemon(&mut sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();

    let finished = drive_aggregate_to_success(&sandbox, &address, &run);
    assert_eq!(
        view_output(&finished),
        aggregate_output(numbers_sum(), 7),
        "{finished}"
    );
    // 崩溃点在 wait：两块已结算，重启后不重读；其余块也只读一次。
    assert_chunk_attempts(&finished, "loop recovered");
    let numbers = read_output(&address, &run, &finished["nodes"]["numbers"]);
    assert_eq!(numbers["text"], json!(numbers_text()));
}

/// in-flight 崩溃窗口：慢调用已经写 `node.started`、还没结算时硬杀。非幂等
/// 写不能在恢复时自动重派发，引擎把它收口成 `paused(interrupted)`，由操作员
/// 裁决；`file.read` 这类只读调用走同一条恢复路径但会自动重派发，所以不单测。
#[test]
fn a_killed_daemon_reports_an_in_flight_call_as_interrupted() {
    let (mut sandbox, address) = daemon_with_web_event_plugin(0x63);
    let flow = json!({
        "ir": "flow/2.0",
        "id": "slowcall",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "slow", "kind": "task", "uses": "slow@1"}],
            "edges": []
        }
    });
    assert_eq!(
        put_definition(
            &address,
            "slowcall",
            &serde_json::to_string(&flow).expect("flow json")
        )
        .status,
        200
    );
    let started = start_run(
        &address,
        "slowcall",
        json!({"slow@1": {"provider": "demo"}}),
        json!({}),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    // 测试插件的 slow 能力睡 5 秒；`node.started` 落盘后才动手，窗口是确定的。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "slow call was never dispatched",
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_record(&address, &run);
            last.borrow()["nodes"]["slow"]["state"] == "started"
        },
        || format!("last run: {}", last.borrow()),
    );
    kill_daemon(&mut sandbox);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    // 重启后插件要重新就绪，recover 之后的 `drive` 会再次解析绑定。
    let service = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(service.status, 200, "{}", service.body);

    let paused = wait_for_pause(&sandbox, &address, &run, "interrupted", None);
    assert_eq!(paused["pause_node"], "slow");
    assert_eq!(paused["nodes"]["slow"]["state"], "started");
    assert_eq!(paused["nodes"]["slow"]["attempts"], 1);

    // in-flight 暂停没有 wait_id（等操作员裁决的节点令牌在裁决时才生成）；
    // 但暂停状态与 attempts 落在 journal 里，再硬杀一次也必须原样恢复。
    kill_daemon(&mut sandbox);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let service = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(service.status, 200, "{}", service.body);
    let paused = wait_for_pause(&sandbox, &address, &run, "interrupted", None);
    assert_eq!(paused["pause_node"], "slow");
    assert_eq!(paused["nodes"]["slow"]["state"], "started");
    assert_eq!(paused["nodes"]["slow"]["attempts"], 1);

    let recovered = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/recover"),
        "application/json",
        &body(&json!({
            "node": "slow",
            "action": "success",
            "output": {"ok": true},
        })),
    );
    assert_eq!(recovered.status, 202, "{}", recovered.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(view_output(&finished), json!({"ok": true}), "{finished}");
    assert_eq!(finished["nodes"]["slow"]["state"], "succeeded");
    assert_eq!(finished["nodes"]["slow"]["attempts"], 1);
}

#[test]
fn the_fibonacci_sample_computes_tail_recursion() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(put_definition(&address, "fib", FIB).status, 200);

    for (n, expected) in [(15, 610), (20, 6765)] {
        let started = start_run(&address, "fib", json!({}), json!({"n": n}));
        assert_eq!(started.status, 202, "{}", started.body);
        let run = started.body["run_id"].as_str().expect("run_id").to_string();
        let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
        assert_eq!(view_output(&finished), json!(expected), "fib({n})");
        assert_eq!(finished["nodes"]["fib"]["state"], "succeeded");
        assert_eq!(finished["nodes"]["fib"]["attempts"], 1);
    }
}
