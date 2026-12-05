#!/usr/bin/env python3
"""stream-panel: 实时事件流示例（机房温度）。

Every second the ticker publishes one temperature reading for "机房 A". The
page opens `/plugin-ui/stream-panel/events` with EventSource and
`/plugin-ui/stream-panel/ws` with a WebSocket; svcd mirrors every
`notifications/*` frame written here to both, so the same reading shows up on
either stream. `tools/call` requests arrive over the WebSocket (or `POST /rpc`)
and answer on the same transport.
"""
import json
import os
import sys
import threading
import time

ROOM = "机房 A"

write_lock = threading.Lock()
started = time.time()
tick = 0


def send(message):
    line = json.dumps(message, separators=(",", ":"), ensure_ascii=False)
    with write_lock:
        sys.stdout.write(line + "\n")
        sys.stdout.flush()


def notify(payload):
    send(
        {
            "jsonrpc": "2.0",
            "method": "notifications/message",
            "params": {"level": "info", "data": payload},
        }
    )


def result(request_id, text):
    payload = {
        "content": [{"type": "text", "text": text}],
        "isError": False,
    }
    # 对象值同时给 structuredContent：清单的 outputSchema 描述的是它，
    # text 保留给不读 structuredContent 的旧客户端（#612）。
    try:
        parsed = json.loads(text)
    except ValueError:
        parsed = None
    if isinstance(parsed, dict):
        payload["structuredContent"] = parsed
    send({"jsonrpc": "2.0", "id": request_id, "result": payload})


def fail(request_id, code, message):
    send({"jsonrpc": "2.0", "id": request_id, "error": {"code": code, "message": message}})


def temperature(tick):
    """A deterministic 21.0–23.4 °C reading so the demo data is reproducible."""
    return round(21.0 + (tick % 7) * 0.4, 1)


def ticker():
    global tick
    while True:
        time.sleep(1)
        with write_lock:
            tick += 1
            current = tick
        notify(
            {
                "kind": "tick",
                "tick": current,
                "room": ROOM,
                "temperature_c": temperature(current),
                "ts": int(time.time() * 1000),
                "uptime_s": round(time.time() - started, 1),
            }
        )


threading.Thread(target=ticker, daemon=True).start()


def handle(request):
    request_id = request.get("id")
    method = request.get("method")

    if method == "svcd.ping":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"ok": True}})
        return
    if method == "svcd.shutdown":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"ok": True}})
        sys.exit(0)
    if method == "svcd.status":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"service": "stream-panel"}})
        return
    if method != "tools/call":
        fail(request_id, -32601, "method not found")
        return

    params = request.get("params") or {}
    capability = params.get("name")
    arguments = params.get("arguments") or {}

    if capability == "status":
        result(
            request_id,
            json.dumps(
                {
                    "service": "stream-panel",
                    "room": ROOM,
                    "temperature_c": temperature(tick),
                    "pid": os.getpid(),
                    "tick": tick,
                    "uptime_s": round(time.time() - started, 1),
                }
            ),
        )
    elif capability == "emit":
        text = arguments.get("text")
        if not isinstance(text, str) or not text:
            fail(request_id, -32602, "emit requires a non-empty string argument: text")
            return
        notify(
            {
                "kind": "emit",
                "room": ROOM,
                "text": text,
                "tick": tick,
                "ts": int(time.time() * 1000),
            }
        )
        result(request_id, "emit queued: " + text)
    else:
        fail(request_id, -32602, "unknown capability: %s" % capability)


for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    try:
        message = json.loads(raw)
    except json.JSONDecodeError:
        continue
    if isinstance(message, dict):
        handle(message)
