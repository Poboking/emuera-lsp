#!/usr/bin/env python3
"""端到端验收：真项目根 + 真语料文件，走 stdio 量冷启动与按键热路径。

用法：python tests/e2e_real.py <emuera-lsp.exe> <游戏根> <一个真实 ERB>
"""
import json
import os
import queue
import subprocess
import sys
import threading
import time


def frame(obj):
    body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
    return b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body


def read_loop(stream, out):
    while True:
        length = None
        while True:
            line = stream.readline()
            if not line:
                return
            line = line.strip()
            if not line:
                break
            if line.lower().startswith(b"content-length:"):
                length = int(line.split(b":", 1)[1].strip())
        if length is None:
            continue
        out.put(json.loads(stream.read(length).decode("utf-8")))


def path_uri(p):
    """绝对路径 → `file:///` URI。

    非 ASCII 必须百分号编码：LSP 客户端（VS Code）就是这么发的，服务端回的也是编码形式；
    不编码的话「回包 URI != 请求 URI」，任何按 URI 匹配的测试都会假挂起。
    """
    from urllib.parse import quote
    p = os.path.abspath(p).replace("\\", "/")
    return "file:///" + quote(p, safe="/:")


def main():
    exe, root, sample = sys.argv[1], sys.argv[2], sys.argv[3]
    raw = open(sample, "rb").read()
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError:
        text = raw.decode("cp932", errors="replace")

    p = subprocess.Popen([exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    q = queue.Queue()
    threading.Thread(target=read_loop, args=(p.stdout, q), daemon=True).start()

    t0 = time.time()
    p.stdin.write(frame({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "processId": None, "capabilities": {}, "rootUri": path_uri(root),
        "initializationOptions": {"debounceMs": 120}}}))
    p.stdin.flush()
    while True:
        m = q.get(timeout=30)
        if m.get("id") == 1:
            caps = m["result"]["capabilities"]
            break
    t_init = (time.time() - t0) * 1000
    print(f"initialize: {t_init:.0f} ms · 能力 {len(caps)} 项 · 同步方式 {caps['textDocumentSync']['change']}")

    p.stdin.write(frame({"jsonrpc": "2.0", "method": "initialized", "params": {}}))
    p.stdin.flush()

    uri = path_uri(sample)
    t1 = time.time()
    p.stdin.write(frame({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
        "textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}}))
    p.stdin.flush()
    while True:
        m = q.get(timeout=60)
        if m.get("method") == "textDocument/publishDiagnostics":
            diags = m["params"]["diagnostics"]
            break
    t_open = (time.time() - t1) * 1000
    print(f"didOpen → 诊断: {t_open:.0f} ms · {len(text.splitlines())} 行 · 诊断 {len(diags)} 条")
    for d in diags[:5]:
        print(f"   L{d['range']['start']['line'] + 1}: {d['message'][:50]}")

    # 按键热路径：模拟增量编辑（在文件中间插入一个字符），量到下一次 publishDiagnostics
    lines = text.splitlines()
    mid = len(lines) // 2
    t2 = time.time()
    p.stdin.write(frame({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
        "textDocument": {"uri": uri, "version": 2},
        "contentChanges": [{
            "range": {"start": {"line": mid, "character": 0}, "end": {"line": mid, "character": 0}},
            "text": " "}]}}))
    p.stdin.flush()
    while True:
        m = q.get(timeout=60)
        if m.get("method") == "textDocument/publishDiagnostics":
            break
    t_edit = (time.time() - t2) * 1000
    print(f"didChange → 诊断: {t_edit:.0f} ms（含 120 ms 去抖）")

    # 等索引进度落地（后台线程，真项目 4,517 文件约数秒）
    wait_until = time.time() + 30
    ready = False
    while time.time() < wait_until and not ready:
        try:
            m = q.get(timeout=1.0)
        except queue.Empty:
            continue
        if m.get("method") == "window/logMessage" and "索引就绪" in (m["params"].get("message") or ""):
            print("  " + m["params"]["message"])
            ready = True

    # 请求类能力
    for method, params in [
        ("textDocument/completion", {"textDocument": {"uri": uri}, "position": {"line": mid, "character": 4}}),
        ("textDocument/completion", {"textDocument": {"uri": uri}, "position": {"line": mid, "character": 4}}),
        ("textDocument/diagnostic", {"textDocument": {"uri": uri}}),
        ("textDocument/semanticTokens/full", {"textDocument": {"uri": uri}}),
        ("textDocument/semanticTokens/range", {"textDocument": {"uri": uri}, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 100, "character": 0}}}),
        ("textDocument/codeLens", {"textDocument": {"uri": uri}}),
        ("textDocument/hover", {"textDocument": {"uri": uri}, "position": {"line": mid, "character": 4}}),
        ("textDocument/semanticTokens/full", {"textDocument": {"uri": uri}}),
        ("textDocument/semanticTokens/range", {"textDocument": {"uri": uri}, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 100, "character": 0}}}),
        ("textDocument/codeLens", {"textDocument": {"uri": uri}}),
        ("textDocument/documentSymbol", {"textDocument": {"uri": uri}}),
        ("workspace/symbol", {"query": "M_KOJO"}),
    ]:
        rid = 100 + hash(method) % 1000
        t = time.time()
        p.stdin.write(frame({"jsonrpc": "2.0", "id": rid, "method": method, "params": params}))
        p.stdin.flush()
        while True:
            m = q.get(timeout=60)
            if m.get("id") == rid:
                break
        dt = (time.time() - t) * 1000
        res = m.get("result")
        if isinstance(res, dict):
            n = len(res.get("items") or res.get("data") or [])
        elif isinstance(res, list):
            n = len(res)
        else:
            n = 0 if res is None else 1
        print(f"{method}: {dt:.0f} ms · {n} 项")

    p.stdin.write(frame({"jsonrpc": "2.0", "id": 999, "method": "shutdown", "params": None}))
    p.stdin.write(frame({"jsonrpc": "2.0", "method": "exit", "params": None}))
    p.stdin.flush()
    time.sleep(0.2)
    p.kill()


if __name__ == "__main__":
    main()
