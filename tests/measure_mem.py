#!/usr/bin/env python3
"""第三轮读数：进程 RSS / 索引耗时 / 宽 workspace/symbol（普通 vs 流式）。

复用 e2e_real.py 的帧读写，避免再写一套 LSP 客户端。
用法：python tests/measure_mem.py <emuera-lsp.exe> <游戏根>
"""
import json
import queue
import subprocess
import sys
import threading
import time

from e2e_real import frame, path_uri, read_loop


def rss_mb(pid):
    """Windows 下读进程工作集（不引第三方库）。"""
    try:
        out = subprocess.check_output(
            ["pwsh", "-NoProfile", "-Command",
             f"(Get-Process -Id {pid}).WorkingSet64"],
            text=True, timeout=20)
        return round(int(out.strip()) / (1024 * 1024), 1)
    except Exception:
        return None


def main():
    exe, root = sys.argv[1], sys.argv[2]
    p = subprocess.Popen([exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    q = queue.Queue()
    threading.Thread(target=read_loop, args=(p.stdout, q), daemon=True).start()

    t0 = time.time()
    p.stdin.write(frame({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "processId": None, "capabilities": {}, "rootUri": path_uri(root)}}))
    p.stdin.flush()
    init = None
    while True:
        m = q.get(timeout=30)
        if m.get("id") == 1:
            init = m
            break
    init_ms = round((time.time() - t0) * 1000)

    p.stdin.write(frame({"jsonrpc": "2.0", "method": "initialized", "params": {}}))
    p.stdin.flush()

    # 等「索引就绪」日志
    index_ms = None
    deadline = time.time() + 90
    while time.time() < deadline:
        try:
            m = q.get(timeout=5)
        except queue.Empty:
            break
        msg = json.dumps(m, ensure_ascii=False)
        if "索引就绪" in msg:
            index_ms = round((time.time() - t0) * 1000)
            break

    time.sleep(0.5)
    rss = rss_mb(p.pid)

    def symbols(query, token, rid, chunk_cap=None):
        params = {"query": query}
        if token:
            params["partialResultToken"] = token
        sw = time.time()
        p.stdin.write(frame({"jsonrpc": "2.0", "id": rid, "method": "workspace/symbol", "params": params}))
        p.stdin.flush()
        chunks = 0
        items = 0
        response_items = 0
        while True:
            m = q.get(timeout=120)
            if m.get("id") == rid:
                response_items = len(m.get("result") or [])
                break
            if m.get("method") == "$/progress":
                chunks += 1
                items += len(m["params"]["value"]["items"])
        return round((time.time() - sw) * 1000), items + response_items, chunks

    plain = symbols("M_KOJO", None, 10)
    stream = symbols("M_KOJO", "p1", 11)

    try:
        p.stdin.write(frame({"jsonrpc": "2.0", "id": 99, "method": "shutdown"}))
        p.stdin.flush()
    except Exception:
        pass
    p.kill()

    caps = len(init["result"]["capabilities"]) if init else 0
    print(f"initialize: {init_ms} ms · 能力 {caps} 项")
    print(f"索引就绪: {index_ms} ms（自进程启动） · RSS {rss} MB")
    print(f"workspace/symbol 普通: {plain[0]} ms / {plain[1]} 条（上限 200）")
    print(f"workspace/symbol 流式: {stream[0]} ms / {stream[1]} 条 / {stream[2]} 块（上限 2000）")


if __name__ == "__main__":
    main()
