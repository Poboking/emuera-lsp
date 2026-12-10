#!/usr/bin/env python3
"""emuera-lsp 的 stdio 协议冒烟：不依赖第三方库。

用法：
    python tests/smoke_stdio.py target/release/emuera-lsp.exe

发三帧（initialize → initialized → didOpen），收 initialize 结果与 publishDiagnostics，
验证「能跟标准 LSP 客户端说话」且「诊断真的从 vendored 词法器出来了」。
读响应放在独立线程 + 超时队列，避免服务端不回 frame 时主进程卡死。
"""
import json
import queue
import subprocess
import sys
import threading


def frame(obj):
    body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
    return b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body


def read_loop(stream, out):
    try:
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
            payload = stream.read(length)
            out.put(json.loads(payload.decode("utf-8")))
    except Exception as e:  # 线程里不吞异常，带回主线程
        out.put({"__error__": repr(e)})


def main():
    exe = sys.argv[1] if len(sys.argv) > 1 else "target/release/emuera-lsp.exe"
    p = subprocess.Popen(
        [exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE
    )
    q = queue.Queue()
    threading.Thread(target=read_loop, args=(p.stdout, q), daemon=True).start()
    try:
        # LSP 握手有次序：initialize 请求 → 等响应 → initialized 通知 → 才能 didOpen。
        # 三帧连写会被 tower-lsp 当作初始化前消息丢弃。
        p.stdin.write(frame({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"processId": None, "rootUri": None, "capabilities": {}},
        }))
        p.stdin.flush()

        init = None
        for _ in range(20):
            try:
                msg = q.get(timeout=0.5)
            except queue.Empty:
                continue
            if "__error__" in msg:
                raise RuntimeError(f"读线程异常: {msg['__error__']}")
            if msg.get("id") == 1:
                init = msg
                break
        assert init is not None, "未收到 initialize 响应"

        p.stdin.write(frame({"jsonrpc": "2.0", "method": "initialized", "params": {}}))
        # 故意放一行未闭合字符串，应触发词法诊断
        p.stdin.write(frame({
            "jsonrpc": "2.0", "method": "textDocument/didOpen",
            "params": {"textDocument": {
                "uri": "file:///smoke.erb", "languageId": "erb", "version": 1,
                "text": "PRINT 1\nPRINTL \"unclosed\n",
            }},
        }))
        p.stdin.flush()

        diag = None
        for _ in range(20):
            try:
                msg = q.get(timeout=0.5)
            except queue.Empty:
                if diag is not None:
                    break
                continue
            if "__error__" in msg:
                raise RuntimeError(f"读线程异常: {msg['__error__']}")
            if msg.get("method") == "textDocument/publishDiagnostics":
                diag = msg

        assert init is not None, "未收到 initialize 响应"
        caps = init["result"]["capabilities"]
        assert caps.get("completionProvider"), "无补全能力"
        assert caps.get("hoverProvider"), "无悬停能力"
        assert caps.get("definitionProvider"), "无定义能力"
        print("initialize OK: completion / hover / definition 均声明")

        assert diag is not None, "未收到 publishDiagnostics"
        ds = diag["params"]["diagnostics"]
        assert len(ds) >= 1, f"期望 1 条词法诊断，实得 {ds}"
        d = ds[0]
        assert d["range"]["start"]["line"] == 1, d
        assert d["source"] == "emuera-lsp", d
        print(f"didOpen OK: 诊断 {len(ds)} 条，line={d['range']['start']['line']}，"
              f"message={d['message']!r}")

        p.stdin.write(frame({"jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": None}))
        p.stdin.write(frame({"jsonrpc": "2.0", "method": "exit", "params": None}))
        p.stdin.flush()
        print("SMOKE PASS")
    finally:
        p.kill()
        p.wait()


if __name__ == "__main__":
    main()
