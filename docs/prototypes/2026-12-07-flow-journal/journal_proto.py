#!/usr/bin/env python3
"""PROTOTYPE — 不要当生产代码。

问题：G2 的「journal 唯一权威 + 周期 snapshot」在 3 步 + loop 的 flow 上，
能不能在 kill -9 后从日志重建并继续？事件数、字节数、fsync 成本、恢复时间
与现有「每 step 一个 checkpoint」差多少？

做法：一个自包含脚本，父进程启动子进程跑一条 flow，在指定崩溃点写 ready 后
父进程 TerminateProcess/SIGKILL；随后父进程只读 journal（或 checkpoint）重建，
打印状态与指标。所有数据写在 `--dir` 下，默认 `target/proto-journal`。

运行：
    python docs/prototypes/2026-12-07-flow-journal/journal_proto.py
    python docs/prototypes/2026-12-07-flow-journal/journal_proto.py --items 200

这不是 UI 原型：问题在持久化/崩溃，必须用真实进程、真实 fsync、真实 kill。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

# 与 G2 决策对齐：这些事件必须 fsync；其余允许按 tick 批量。
FSYNC_EVENTS = {
    "run.queued",
    "step.dispatched",
    "step.completed",
    "run.finished",
    "notification.queued",
}

# (step, effect, idempotent)
STEPS = [("a", "write", False), ("loop", "read", True), ("c", "write", False)]


def blob(root: Path, value) -> str:
    """内容寻址；大对象不进 journal。"""
    data = json.dumps(value, sort_keys=True, ensure_ascii=False).encode("utf-8")
    digest = hashlib.sha256(data).hexdigest()
    path = root / "blobs" / digest
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        with open(path, "r+b") as handle:
            os.fsync(handle.fileno())
    return "sha256:" + digest


def initial_state(items: int) -> dict:
    steps = {}
    for sid, effect, idempotent in STEPS:
        steps[sid] = {
            "state": "pending",
            "attempts": 0,
            "output": None,
            "effect": effect,
            "idempotent": idempotent,
        }
    return {
        "run": "r-proto",
        "state": "queued",
        "steps": steps,
        "loop": {
            "items": items,
            "status": ["pending"] * items,
            "outputs": [None] * items,
        },
    }


class Metrics:
    def __init__(self, path: Path):
        self.path = path
        self.handle = open(path, "a", encoding="utf-8")

    def add(self, kind: str, **fields):
        record = {"kind": kind, "at": time.time(), **fields}
        self.handle.write(json.dumps(record, ensure_ascii=False) + "\n")
        self.handle.flush()

    def close(self):
        self.handle.close()


class Journal:
    def __init__(self, root: Path, metrics: Metrics, fsync_mode: str, fsync_batch: int):
        self.path = root / "journal.jsonl"
        self.handle = open(self.path, "a", encoding="utf-8")
        self.metrics = metrics
        self.fsync_mode = fsync_mode
        self.fsync_batch = max(1, fsync_batch)
        self.seq = 0
        self.events = 0
        self.fsyncs = 0
        self.fsync_ms = 0.0
        self.pending = 0

    def append(self, kind: str, **fields) -> dict:
        self.seq += 1
        record = {"v": 1, "seq": self.seq, "at": time.time(), "type": kind, **fields}
        line = json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n"
        self.handle.write(line)
        self.handle.flush()
        if kind in FSYNC_EVENTS:
            self.pending += 1
            if self.fsync_mode == "event" or self.pending >= self.fsync_batch:
                self.commit()
        self.events += 1
        return record

    def commit(self):
        """把自上次 commit 以来的关键事件一次 fsync；tick 批次就是这里。"""
        if self.pending == 0:
            return
        start = time.perf_counter()
        os.fsync(self.handle.fileno())
        elapsed = (time.perf_counter() - start) * 1000
        self.fsyncs += 1
        self.fsync_ms += elapsed
        self.metrics.add("fsync", event="batch", seq=self.seq,
                         count=self.pending, ms=elapsed)
        self.pending = 0

    def close(self):
        self.commit()
        self.handle.close()


def save_snapshot(root: Path, seq: int, state: dict, metrics: Metrics):
    data = json.dumps({"seq": seq, "state": state}, ensure_ascii=False).encode("utf-8")
    tmp = root / "snapshot.json.tmp"
    tmp.write_bytes(data)
    with open(tmp, "r+b") as handle:
        os.fsync(handle.fileno())
    os.replace(tmp, root / "snapshot.json")
    metrics.add("snapshot", seq=seq, bytes=len(data))


def save_checkpoint(root: Path, label: str, state: dict, metrics: Metrics):
    data = json.dumps(state, ensure_ascii=False).encode("utf-8")
    tmp = root / "checkpoint.json.tmp"
    start = time.perf_counter()
    tmp.write_bytes(data)
    with open(tmp, "r+b") as handle:
        os.fsync(handle.fileno())
    elapsed = (time.perf_counter() - start) * 1000
    os.replace(tmp, root / "checkpoint.json")
    metrics.add("fsync", event="checkpoint", label=label, ms=elapsed)
    metrics.add("checkpoint", label=label, bytes=len(data))


def crash(root: Path, point: str, metrics: Metrics, journal: Journal | None = None):
    """子进程停在这里等父进程杀；父进程看到 ready 后 TerminateProcess/SIGKILL。"""
    if journal is not None:
        journal.commit()  # 崩溃点前把本 tick 的关键事件落盘
    (root / "ready").write_text(point, encoding="utf-8")
    metrics.add("ready", point=point)
    while True:
        time.sleep(1)


def maybe_crash(root: Path, expected: str, actual: str, metrics: Metrics,
                journal: Journal | None = None):
    if expected == actual:
        crash(root, expected, metrics, journal)


def run_journal(root: Path, state: dict, args, metrics: Metrics):
    journal = Journal(root, metrics, args.fsync_mode, args.fsync_batch)
    journal.append("run.queued", input=blob(root, {"input": args.items}))
    maybe_crash(root, "queued", args.crash_at, metrics, journal)

    state["state"] = "running"
    journal.append("run.started")

    # step a：非幂等写，用来验证 in-flight 未知。
    journal.append("step.admitted", step="a")
    journal.append("step.dispatched", step="a", attempt=1, item=None,
                   input=blob(root, {"a": 1}))
    maybe_crash(root, "dispatched", args.crash_at, metrics, journal)
    output_a = {"a": 1}
    journal.append("step.completed", step="a", attempt=1, item=None,
                   output=blob(root, output_a))
    maybe_crash(root, "completion", args.crash_at, metrics, journal)
    journal.append("step.settled", step="a", state="succeeded",
                   item=None, output=blob(root, output_a))
    state["steps"]["a"].update(state="succeeded", attempts=1, output=output_a)

    # loop：读，幂等；每项一次 dispatch/completed/settled。
    journal.append("step.admitted", step="loop")
    next_snapshot = args.snapshot_every
    for index in range(args.items):
        journal.append("step.admitted", step="loop", item=index)
        journal.append("step.dispatched", step="loop", attempt=1, item=index,
                       input=blob(root, {"i": index}))
        maybe_crash(root, "loop", args.crash_at, metrics, journal)
        output = {"item": index}
        journal.append("step.completed", step="loop", attempt=1, item=index,
                       output=blob(root, output))
        journal.append("step.settled", step="loop", state="succeeded",
                       item=index, output=blob(root, output))
        state["loop"]["status"][index] = "done"
        state["loop"]["outputs"][index] = output
        if journal.seq >= next_snapshot:
            save_snapshot(root, journal.seq, state, metrics)
            next_snapshot += args.snapshot_every
    state["steps"]["loop"].update(state="succeeded", attempts=1,
                                  output=state["loop"]["outputs"])

    # gate：在 c 前暂停，验证 paused 跨重启。
    journal.append("step.admitted", step="c")
    journal.append("gate.paused", step="c")
    maybe_crash(root, "paused", args.crash_at, metrics, journal)
    journal.append("gate.approved", step="c")
    journal.append("step.dispatched", step="c", attempt=1, item=None,
                   input=blob(root, {"c": 1}))
    output_c = {"c": 1}
    journal.append("step.completed", step="c", attempt=1, item=None,
                   output=blob(root, output_c))
    journal.append("step.settled", step="c", state="succeeded",
                   item=None, output=blob(root, output_c))
    state["steps"]["c"].update(state="succeeded", attempts=1, output=output_c)

    state["state"] = "succeeded"
    journal.append("run.finished", state="succeeded")
    journal.close()


def run_checkpoint(root: Path, state: dict, args, metrics: Metrics):
    """对照组：现有语义，step 结算后才落一个全量 checkpoint。"""
    save_checkpoint(root, "queued", state, metrics)
    maybe_crash(root, "queued", args.crash_at, metrics)

    state["state"] = "running"
    # a：先 dispatch、后完成；checkpoint 只在完成后写。
    state["steps"]["a"]["state"] = "running"
    maybe_crash(root, "dispatched", args.crash_at, metrics)
    output_a = {"a": 1}
    state["steps"]["a"].update(state="succeeded", attempts=1, output=output_a)
    maybe_crash(root, "completion", args.crash_at, metrics)
    save_checkpoint(root, "a", state, metrics)

    # loop：中途崩溃时，checkpoint 里 loop 仍 pending。
    state["steps"]["loop"]["state"] = "running"
    for index in range(args.items):
        state["loop"]["status"][index] = "done"
        state["loop"]["outputs"][index] = {"item": index}
        maybe_crash(root, "loop", args.crash_at, metrics)
    state["steps"]["loop"].update(state="succeeded", attempts=1,
                                  output=state["loop"]["outputs"])
    save_checkpoint(root, "loop", state, metrics)

    # gate：a/loop 已落盘，c 前暂停。
    state["steps"]["c"]["state"] = "running"
    maybe_crash(root, "paused", args.crash_at, metrics)
    output_c = {"c": 1}
    state["steps"]["c"].update(state="succeeded", attempts=1, output=output_c)
    save_checkpoint(root, "c", state, metrics)

    state["state"] = "succeeded"
    save_checkpoint(root, "finished", state, metrics)


def child(args):
    root = Path(args.dir)
    root.mkdir(parents=True, exist_ok=True)
    metrics = Metrics(root / "metrics.jsonl")
    state = initial_state(args.items)
    try:
        if args.engine == "journal":
            run_journal(root, state, args, metrics)
        else:
            run_checkpoint(root, state, args, metrics)
    finally:
        metrics.close()


def read_journal(root: Path):
    snapshot = {"seq": 0, "state": initial_state(
        json.loads((root / "meta.json").read_text(encoding="utf-8"))["items"])}
    if (root / "snapshot.json").exists():
        snapshot = json.loads((root / "snapshot.json").read_text(encoding="utf-8"))
    events = []
    previous = snapshot["seq"]
    path = root / "journal.jsonl"
    if path.exists():
        for line in path.read_text(encoding="utf-8").splitlines():
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                break  # 崩溃留下的半行：只接受最后一个完整前缀
            if record.get("seq") <= snapshot["seq"]:
                continue
            if record.get("seq") != previous + 1:
                break
            events.append(record)
            previous = record["seq"]
    return snapshot, events


def recover_journal(root: Path) -> dict:
    snapshot, events = read_journal(root)
    state = snapshot["state"]
    inflight = {}
    for event in events:
        kind = event["type"]
        step = event.get("step")
        item = event.get("item")
        attempt = event.get("attempt", 1)
        if kind == "run.queued":
            state["state"] = "queued"
        elif kind == "run.started":
            state["state"] = "running"
        elif kind == "step.dispatched":
            state["steps"][step]["state"] = "running"
            state["steps"][step]["attempts"] = attempt
            inflight[(step, item, attempt)] = True
            if item is not None:
                state["loop"]["status"][item] = "running"
        elif kind in ("step.completed", "step.settled"):
            if item is None:
                state["steps"][step]["state"] = "succeeded"
                state["steps"][step]["output"] = event.get("output")
            else:
                state["loop"]["status"][item] = "done"
                state["loop"]["outputs"][item] = event.get("output")
            inflight.pop((step, item, attempt), None)
        elif kind == "gate.paused":
            state["state"] = "paused"
            state["pause_reason"] = "gate"
        elif kind == "run.finished":
            state["state"] = "succeeded"
            inflight.clear()

    unknown = [
        {"step": step, "item": item, "attempt": attempt,
         "effect": state["steps"][step]["effect"],
         "idempotent": state["steps"][step]["idempotent"]}
        for (step, item, attempt) in inflight
    ]
    action = "continue"
    if state["state"] == "queued":
        action = "requeue"
    elif state["state"] == "paused":
        action = "restore_paused"
    elif unknown:
        risky = [u for u in unknown if u["effect"] == "write" and not u["idempotent"]]
        if risky:
            state["state"] = "paused"
            state["pause_reason"] = "interrupted"
            action = "pause_unknown_write"
        else:
            action = "retry_unknown_read"
    return {
        "state": state,
        "events": len(events),
        "unknown": unknown,
        "action": action,
    }


def recover_checkpoint(root: Path) -> dict:
    path = root / "checkpoint.json"
    if not path.exists():
        return {"state": initial_state(json.loads(
            (root / "meta.json").read_text(encoding="utf-8"))["items"]),
            "events": 0, "unknown": [], "action": "start_from_scratch"}
    state = json.loads(path.read_text(encoding="utf-8"))
    meta = json.loads((root / "meta.json").read_text(encoding="utf-8"))
    if meta.get("scenario") == "queued":
        action = "requeue"
    elif meta.get("scenario") == "paused":
        action = "rerun_c_gate_state_lost"
    elif state["state"] == "succeeded":
        action = "already_finished"
    elif state["steps"]["a"]["state"] == "pending":
        action = "rerun_from_start"
    elif state["steps"]["loop"]["state"] == "pending":
        action = "rerun_loop_from_start"
    else:
        action = "continue"
    return {"state": state, "events": 0, "unknown": [], "action": action}


def build_metrics(root: Path) -> dict:
    fsyncs = 0
    fsync_ms = 0.0
    snapshot_bytes = 0
    checkpoint_bytes = 0
    for line in (root / "metrics.jsonl").read_text(encoding="utf-8").splitlines():
        record = json.loads(line)
        if record["kind"] == "fsync":
            fsyncs += 1
            fsync_ms += record["ms"]
        elif record["kind"] == "snapshot":
            snapshot_bytes += record["bytes"]
        elif record["kind"] == "checkpoint":
            checkpoint_bytes += record["bytes"]
    journal = root / "journal.jsonl"
    checkpoint = root / "checkpoint.json"
    return {
        "events": len(journal.read_text(encoding="utf-8").splitlines()) if journal.exists() else 0,
        "journal_bytes": journal.stat().st_size if journal.exists() else 0,
        "fsyncs": fsyncs,
        "fsync_ms": fsync_ms,
        "snapshot_bytes": snapshot_bytes,
        "checkpoint_bytes": checkpoint.stat().st_size if checkpoint.exists() else 0,
        "checkpoint_writes": checkpoint_bytes,
    }


def run_one(base: Path, scenario: str, engine: str, args) -> dict:
    root = base / scenario / engine
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(parents=True)
    (root / "meta.json").write_text(
        json.dumps({"items": args.items, "scenario": scenario, "engine": engine}),
        encoding="utf-8")

    child_engine = "checkpoint" if engine == "checkpoint" else "journal"
    fsync_mode = "tick" if engine == "journal-tick" else "event"
    command = [
        sys.executable, str(Path(__file__).resolve()), "child",
        "--dir", str(root), "--engine", child_engine, "--items", str(args.items),
        "--snapshot-every", str(args.snapshot_every), "--crash-at", scenario,
        "--fsync-mode", fsync_mode, "--fsync-batch", str(args.fsync_batch),
    ]
    process = subprocess.Popen(command, stdout=subprocess.DEVNULL,
                               stderr=subprocess.PIPE)
    ready = root / "ready"
    deadline = time.time() + 10
    while not ready.exists() and process.poll() is None and time.time() < deadline:
        time.sleep(0.01)
    if ready.exists():
        process.kill()
        process.wait(timeout=5)
    else:
        _, stderr = process.communicate()
        raise RuntimeError(f"child did not reach crash point {scenario}: {stderr.decode()}")

    started = time.perf_counter()
    if engine.startswith("journal"):
        recovered = recover_journal(root)
    else:
        recovered = recover_checkpoint(root)
    recovery_ms = (time.perf_counter() - started) * 1000

    metrics = build_metrics(root)
    lost = 0
    if engine == "checkpoint" and scenario in {"dispatched", "completion"}:
        lost = 1
    if engine == "checkpoint" and scenario == "loop":
        lost = args.items
    return {"scenario": scenario, "engine": engine, "recovery_ms": recovery_ms,
            "lost": lost, **metrics, "recovered": recovered}


def markdown(rows: list[dict], items: int) -> str:
    lines = [
        "# flow journal 崩溃恢复原型：结果",
        "",
        f"日期：{time.strftime('%Y-%m-%d %H:%M:%S')}；loop items={items}。",
        "这是 `PROTOTYPE` 生成的数字，用来回答「journal + snapshot 是否可行」，不是生产基准。",
        "",
        "| 场景 | 引擎 | 事件 | journal B | fsync | fsync ms | snapshot B | checkpoint B | 恢复 ms | 丢失进度 | 恢复动作 |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    for row in rows:
        lines.append(
            "| {scenario} | {engine} | {events} | {journal_bytes} | {fsyncs} | "
            "{fsync_ms:.2f} | {snapshot_bytes} | {checkpoint_bytes} | "
            "{recovery_ms:.2f} | {lost} | {action} |".format(
                scenario=row["scenario"], engine=row["engine"],
                events=row["events"], journal_bytes=row["journal_bytes"],
                fsyncs=row["fsyncs"], fsync_ms=row["fsync_ms"],
                snapshot_bytes=row["snapshot_bytes"],
                checkpoint_bytes=row["checkpoint_bytes"],
                recovery_ms=row["recovery_ms"], lost=row["lost"],
                action=row["recovered"]["action"]))
    lines += [
        "",
        "## 读法",
        "",
        "- `journal` 是 G2 模型：journal 唯一权威，事件到 step/attempt/item；",
          "`snapshot` 每 N 条事件落一次，恢复时 replay 尾部。",
        "- `journal-event` / `journal-tick` 的事件与字节相同；tick 只减少 fsync。",
        "  tick 的 commit 必须发生在 invoke / ack 之前；原型在崩溃点前 commit。",
        "- `checkpoint` 是对照组：每 step 结算后落一个全量 JSON；loop 中途崩溃时",
          "最后一个 checkpoint 仍在 loop 之前，因此丢失整段 loop。",
        "- `dispatched` / `completion` 场景模拟非幂等写：journal 能识别「有 intent、",
          "无 result」并暂停同一 run；checkpoint 只能从上一个已完成 step 重跑。",
        "- `paused` 场景：journal 恢复 `paused`；checkpoint 只有 a/loop 的落盘，c 前",
          "的暂停状态不在 checkpoint 里。",
        "- 数字是单机文件系统上的量级参考；fsync 受磁盘、杀进程时机影响，不做绝对结论。",
        "- snapshot 现在每 N 条事件存全量 loop outputs；1000 项时 snapshot 比 journal 还大。",
        "  T1 应改成紧凑状态（状态位 + output 引用），或只在 step 边界 snapshot。",
        "- 每个 item 现在 4 条事件（admitted/dispatched/completed/settled）；completed 与",
        "  settled 可合并，item admitted 可省，事件数还有约一半空间。",
        "- gate.paused / gate.approved 不在 G2 Q5 的强制 fsync 列表里；进程崩溃不丢页缓存，",
        "  断电会。T1 要补 fsync，或暂停前先 snapshot，否则恢复可能绕过审批。",
    ]
    return "\n".join(lines) + "\n"


def all_runs(args):
    base = Path(args.dir)
    if base.exists():
        shutil.rmtree(base)
    base.mkdir(parents=True)
    scenarios = ["queued", "dispatched", "completion", "paused", "loop"]
    rows = []
    for scenario in scenarios:
        for engine in ("journal-event", "journal-tick", "checkpoint"):
            row = run_one(base, scenario, engine, args)
            rows.append(row)
            print(f"{scenario:12} {engine:10} events={row['events']:4} "
                  f"fsync={row['fsyncs']:3} recovery={row['recovery_ms']:.2f}ms "
                  f"action={row['recovered']['action']} lost={row['lost']}")
    report = markdown(rows, args.items)
    out = Path(args.out) if args.out else Path(__file__).resolve().parent / "findings.md"
    out.write_text(report, encoding="utf-8")
    print(f"\nwrote {out}")


def main():
    # 让 `python journal_proto.py --items 200` 等价于 `... all --items 200`。
    if len(sys.argv) == 1 or (len(sys.argv) > 1 and sys.argv[1].startswith("--")):
        sys.argv.insert(1, "all")
    parser = argparse.ArgumentParser(description="PROTOTYPE: flow journal crash recovery")
    sub = parser.add_subparsers(dest="command")

    child_parser = sub.add_parser("child")
    child_parser.add_argument("--dir", required=True)
    child_parser.add_argument("--engine", choices=["journal", "checkpoint"], required=True)
    child_parser.add_argument("--items", type=int, default=200)
    child_parser.add_argument("--snapshot-every", type=int, default=100)
    child_parser.add_argument("--crash-at", default="")
    child_parser.add_argument("--fsync-mode", choices=["event", "tick"], default="event")
    child_parser.add_argument("--fsync-batch", type=int, default=32)

    default = sub.add_parser("all")
    default.add_argument("--dir", default="target/proto-journal")
    default.add_argument("--items", type=int, default=200)
    default.add_argument("--snapshot-every", type=int, default=100)
    default.add_argument("--fsync-batch", type=int, default=32)
    default.add_argument("--out", default="")

    args = parser.parse_args()
    if args.command == "child":
        child(args)
        return
    if args.command is None:
        args.command = "all"
        args.dir = "target/proto-journal"
        args.items = 200
        args.snapshot_every = 100
        args.fsync_batch = 32
        args.out = ""
    all_runs(args)


if __name__ == "__main__":
    main()
