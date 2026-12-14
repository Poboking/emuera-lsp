#!/usr/bin/env python3
"""协议层对抗性审计：用真语料把「编辑器实际会发的操作」逐条跑一遍，检查结果是否**可用**。

与 tests/wire.rs 的分工：wire 用合成小文件钉协议形状（快、无外部依赖）；
这里用真项目真文件跑组合操作，找的是「形状对但内容胡来」的问题（列错、跳到错位置、
rename 改错范围、legend 对不上、无项目根时崩）。

用法：python tests/audit.py <emuera-lsp.exe> <游戏根>
失败即非零退出（带语料时才跑，CI 里没有语料会自动跳过）。
"""
import json
import os
import queue
import subprocess
import sys
import threading
import time
import traceback

from e2e_real import frame, path_uri

FAILS = []
CHECKS = 0
READ_ERRORS = []
STDERR_LINES = []


def check(name, cond, detail=""):
    global CHECKS
    CHECKS += 1
    if cond:
        print(f"  ok   {name}")
    else:
        print(f"  FAIL {name} {detail}")
        FAILS.append(name)


def _read_loop(stream, out):
    """帧读取：异常必须显形，否则只是「测试超时」而看不出真因。"""
    while True:
        try:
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
        except Exception as e:  # noqa: BLE001
            READ_ERRORS.append(repr(e))
            return


class Client:
    def __init__(self, exe, root=None, options=None):
        self.p = subprocess.Popen([exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE)
        self.q = queue.Queue()
        threading.Thread(target=_read_loop, args=(self.p.stdout, self.q), daemon=True).start()
        threading.Thread(target=self._drain_stderr, daemon=True).start()
        self.next_id = 1
        params = {"processId": None, "capabilities": {}}
        if root:
            params["rootUri"] = path_uri(root)
        if options:
            params["initializationOptions"] = options
        self.init = self.request("initialize", params)
        self.notify("initialized", {})

    def _drain_stderr(self):
        for line in self.p.stderr:
            STDERR_LINES.append(line.decode("utf-8", "replace").rstrip())

    def send(self, obj):
        self.p.stdin.write(frame(obj))
        self.p.stdin.flush()

    def request(self, method, params, timeout=120):
        i = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
        deadline = time.time() + timeout
        while True:
            left = deadline - time.time()
            if left <= 0:
                raise TimeoutError(f"{method} 超时（read_errors={READ_ERRORS}）")
            try:
                m = self.q.get(timeout=left)
            except queue.Empty:
                raise TimeoutError(f"{method} 无响应（read_errors={READ_ERRORS}）")
            if m.get("id") == i:
                return m

    def notify(self, method, params):
        self.send({"jsonrpc": "2.0", "method": method, "params": params})

    def wait_diag(self, uri, timeout=30):
        deadline = time.time() + timeout
        while True:
            left = deadline - time.time()
            if left <= 0:
                raise TimeoutError(f"没等到 {uri} 的 publishDiagnostics")
            m = self.q.get(timeout=left)
            if m.get("method") == "textDocument/publishDiagnostics" and m["params"]["uri"] == uri:
                return m["params"]["diagnostics"]

    def open(self, path, text=None):
        uri = path_uri(path)
        if text is None:
            raw = open(path, "rb").read()
            try:
                text = raw.decode("utf-8-sig")
            except UnicodeDecodeError:
                text = raw.decode("cp932", errors="replace")
        self.notify("textDocument/didOpen", {"textDocument": {
            "uri": uri, "languageId": "erb", "version": 1, "text": text}})
        return uri, text, self.wait_diag(uri)


def pos(line, ch):
    return {"line": line, "character": ch}


def main():
    exe, root = sys.argv[1], sys.argv[2]
    erb = os.path.join(root, "ERB")
    sample = None
    for dirpath, _dirs, files in os.walk(erb):
        if "ANOTHER_TALK.ERB" in files:
            sample = os.path.join(dirpath, "ANOTHER_TALK.ERB")
            break
    if not sample:
        print("找不到样例文件 ANOTHER_TALK.ERB")
        return 2

    print("=== 1. 无项目根（单文件打开）也不该崩 ===")
    c0 = Client(exe, root=None)
    caps0 = c0.init["result"]["capabilities"]
    check("capabilities 非空", len(caps0) >= 15, f"{len(caps0)} 项")
    uri0 = path_uri(sample)
    c0.notify("textDocument/didOpen", {"textDocument": {
        "uri": uri0, "languageId": "erb", "version": 1, "text": "@T\nPRINTFORML 测试\nRETURN\n"}})
    r = c0.request("textDocument/completion", {"textDocument": {"uri": uri0}, "position": pos(1, 0)})
    items = (r.get("result") or {}).get("items") or []
    check("无项目根仍有语句补全", len(items) > 100, f"{len(items)} 项")
    h = c0.request("textDocument/hover", {"textDocument": {"uri": uri0}, "position": pos(1, 1)})
    check("无项目根悬停不崩", "result" in h, str(h)[:80])
    c0.p.kill()

    print("=== 2. 真语料：诊断 / 符号 / 语义 ===")
    c = Client(exe, root=root, options={"codeLens": True, "debounceMs": 60})
    caps = c.init["result"]["capabilities"]
    ready = False
    for _ in range(150):
        r = c.request("workspace/symbol", {"query": "M_KOJO_MESSAGE"})
        if r.get("result"):
            ready = True
            break
        time.sleep(0.2)
    check("索引就绪（workspace/symbol 有结果）", ready)

    uri, text, diags = c.open(sample)
    lines = text.split("\n")
    check("语料文件零诊断", len(diags) == 0, f"{len(diags)} 条：{diags[:2]}")

    # 工作区级 pull 诊断：真语料上是「全部打开文档 + 索引里带诊断的已关闭文件」。
    wd = c.request("workspace/diagnostic", {"previousResultIds": [], "identifier": None})
    wd_items = (wd.get("result") or {}).get("items") or []
    check("workspace/diagnostic 有报告", len(wd_items) >= 1, f"{len(wd_items)} 份")
    check("workspace/diagnostic 覆盖打开的文件",
          any(x.get("uri") == uri for x in wd_items), str(wd_items)[:120])
    prev = [{"uri": x.get("uri"), "value": x.get("resultId")} for x in wd_items]
    wd2 = c.request("workspace/diagnostic", {"previousResultIds": prev, "identifier": None})
    again = (wd2.get("result") or {}).get("items") or []
    check("workspace/diagnostic 未变时回 unchanged",
          bool(again) and all(x.get("kind") == "unchanged" for x in again), str(again)[:120])

    dd = c.request("textDocument/diagnostic", {"textDocument": {"uri": uri}})["result"] or {}
    check("单文档 pull 诊断带 resultId", bool(dd.get("resultId")), str(dd)[:80])
    dd2 = c.request("textDocument/diagnostic",
                    {"textDocument": {"uri": uri}, "previousResultId": dd.get("resultId")})["result"] or {}
    check("previousResultId 命中时回 unchanged", dd2.get("kind") == "unchanged", str(dd2)[:80])

    ds = c.request("textDocument/documentSymbol", {"textDocument": {"uri": uri}})["result"] or []
    check("文档符号非空", len(ds) > 0, f"{len(ds)} 项")
    check("文档符号是嵌套 DocumentSymbol", bool(ds) and "range" in ds[0] and "selectionRange" in ds[0],
          f"{ds[0] if ds else None}")

    legend = caps["semanticTokensProvider"]["legend"]["tokenTypes"]
    st = c.request("textDocument/semanticTokens/full", {"textDocument": {"uri": uri}})["result"]["data"]
    decoded = []
    line, ch = 0, 0
    for i in range(0, len(st), 5):
        dl, dc, ln, tt, _mod = st[i:i + 5]
        line += dl
        ch = dc if dl else ch + dc
        snippet = lines[line][ch:ch + ln] if line < len(lines) else ""
        decoded.append((line, ch, legend[tt], snippet))
    check("语义高亮有 token", len(decoded) > 100, f"{len(decoded)} 个")
    fn_tokens = [d for d in decoded if d[2] == "function"]
    check("有 function 类 token", len(fn_tokens) > 5, f"{len(fn_tokens)} 个")
    ident_ok = all(t.replace("$", "").replace("@", "").replace("_", "a").isalnum()
                   for _l, _c, _k, t in fn_tokens[:60])
    check("function token 落在标识符上", ident_ok, f"{fn_tokens[:3]}")

    print("=== 3. 跳转 / 引用 / 重命名 / 高亮 ===")
    call_line = next((i for i, l in enumerate(lines) if l.strip().upper().startswith("CALL ")), None)
    check("样例里存在 CALL 行", call_line is not None)
    if call_line is not None:
        row = lines[call_line]
        col = row.upper().index("CALL ") + 5
        d = c.request("textDocument/definition", {"textDocument": {"uri": uri}, "position": pos(call_line, col)})
        res = d.get("result")
        check("CALL 目标可跳转", bool(res), f"{res}")
        if res:
            # 客户端要同时接受 `Location` / `LocationLink` / `Location[]` 三种形状（协议允许）
            check("跳转结果是对象或数组", isinstance(res, (dict, list)), type(res).__name__)
            tgt = res[0] if isinstance(res, list) and res else res
            rng = tgt.get("targetSelectionRange") or tgt.get("targetRange") or tgt.get("range")
            check("跳转带范围", isinstance(rng, dict) and "start" in rng, json.dumps(res, ensure_ascii=False)[:160])
            check("跳转位置合法", bool(rng) and rng["start"]["line"] >= 0, f"{rng}")
            r = c.request("textDocument/references", {"textDocument": {"uri": uri},
                                                      "position": pos(call_line, col),
                                                      "context": {"includeDeclaration": True}})
            refs = r.get("result") or []
            check("引用非空", len(refs) >= 1, f"{len(refs)} 处")
            prep = c.request("textDocument/prepareRename", {"textDocument": {"uri": uri},
                                                           "position": pos(call_line, col)})
            check("prepareRename 有范围", prep.get("result") is not None, str(prep.get("result"))[:60])
            rn = c.request("textDocument/rename", {"textDocument": {"uri": uri},
                                                   "position": pos(call_line, col),
                                                   "newName": "AUDIT_RENAMED"})
            we = rn.get("result") or {}
            changes = we.get("changes") or {}
            edit_count = sum(len(v) for v in changes.values())
            check("rename 有编辑", edit_count >= 1, f"{edit_count} 处")
            if edit_count:
                uri_key = next(iter(changes))
                e0 = changes[uri_key][0]
                rng = e0["range"]
                if uri_key == uri:
                    covered = lines[rng["start"]["line"]][rng["start"]["character"]:rng["end"]["character"]]
                    check("rename 覆盖的原文是标识符",
                          covered.replace("_", "a").replace("@", "").replace("$", "").isalnum(),
                          f"'{covered}'")
                check("rename 新名一致", e0["newText"] == "AUDIT_RENAMED", e0["newText"])

    hl = c.request("textDocument/documentHighlight", {"textDocument": {"uri": uri},
                                                     "position": pos(call_line or 0, 0)})
    check("documentHighlight 有响应", hl.get("result") is not None)

    print("=== 4. 折叠 / 选择范围 / 悬停 ===")
    folds = c.request("textDocument/foldingRange", {"textDocument": {"uri": uri}})["result"] or []
    check("折叠区间非空", len(folds) > 0, f"{len(folds)} 段")
    sel = c.request("textDocument/selectionRange", {"textDocument": {"uri": uri},
                                                    "positions": [pos(call_line or 0, 1)]})["result"] or []
    depth, node = 0, (sel[0] if sel else None)
    while node:
        depth += 1
        node = node.get("parent")
    check("选择范围有层级链", depth >= 2, f"深度 {depth}")

    hov_hit = None
    for i, l in enumerate(lines[:400]):
        up = l.upper()
        for fn in ("GETCHARA", "PRINTFORM", "CALLNAME"):
            if fn in up:
                hov_hit = (i, up.index(fn))
                break
        if hov_hit:
            break
    if hov_hit:
        hv = c.request("textDocument/hover", {"textDocument": {"uri": uri},
                                             "position": pos(hov_hit[0], hov_hit[1] + 1)}).get("result")
        check("悬停有内容", bool(hv), f"{str(hv)[:80]}")

    print("=== 5. 诊断边界：畸形输入 ===")
    bad_uri = path_uri(os.path.join(root, "ERB", "__audit_bad.ERB"))
    c.notify("textDocument/didOpen", {"textDocument": {
        "uri": bad_uri, "languageId": "erb", "version": 1,
        "text": "@T\nPRINTFORML 未闭合{FLAG:1\nRETURN\n"}})
    got = c.wait_diag(bad_uri)
    check("未闭合 FORM 串被报出", len(got) >= 1, f"{got[:2]}")
    pull = c.request("textDocument/diagnostic", {"textDocument": {"uri": bad_uri}})["result"]["items"]
    check("pull 与 push 诊断一致", len(pull) == len(got), f"pull {len(pull)} / push {len(got)}")

    print("=== 6. UTF-16 列口径（emoji 在前） ===")
    emoji_uri = path_uri(os.path.join(root, "ERB", "__audit_emoji.ERB"))
    emoji_text = "@AUDIT😀\nPRINTFORML 前😀后\nCALL AUDIT😀\nRETURN\n"
    c.notify("textDocument/didOpen", {"textDocument": {
        "uri": emoji_uri, "languageId": "erb", "version": 1, "text": emoji_text}})
    try:
        c.wait_diag(emoji_uri)
    except TimeoutError:
        pass
    d = c.request("textDocument/definition", {"textDocument": {"uri": emoji_uri}, "position": pos(2, 6)})
    res = d.get("result")
    if res:
        tgt = res[0] if isinstance(res, list) and res else res
        rng = tgt.get("targetSelectionRange") or tgt.get("targetRange") or tgt.get("range")
        check("emoji 行号正确", rng["start"]["line"] == 0, rng)
        check("emoji UTF-16 列正确（起始 1 / 结束 8）",
              rng["start"]["character"] == 1 and rng["end"]["character"] == 8, rng)
    else:
        check("emoji 行跳转有效", False, str(d)[:120])

    print("=== 7. code lens（显式开启） ===")
    lens_resp = c.request("textDocument/codeLens", {"textDocument": {"uri": uri}})
    if "result" not in lens_resp:
        print("   codeLens 原始响应：" + json.dumps(lens_resp, ensure_ascii=False)[:300])
    lens = lens_resp.get("result") or []
    check("code lens 有条目", len(lens) > 0, f"{len(lens)} 条")
    if lens:
        check("有引用计数的 lens 带命令", any(l.get("command") for l in lens),
              f"{sum(1 for l in lens if l.get('command'))}/{len(lens)}")

    print("=== 8. 大文件与语义区间 ===")
    big = None
    for dirpath, _dirs, files in os.walk(erb):
        for f in files:
            p = os.path.join(dirpath, f)
            if f.upper().startswith("M_KOJO_K58_1_") and os.path.getsize(p) > 1_500_000:
                big = p
                break
        if big:
            break
    if big:
        buri, btext, bdiag = c.open(big)
        check("大文件零诊断", len(bdiag) == 0, f"{len(bdiag)} 条")
        rng = c.request("textDocument/semanticTokens/range", {"textDocument": {"uri": buri},
                                                             "range": {"start": pos(0, 0), "end": pos(200, 0)}})
        data = (rng.get("result") or {}).get("data") or []
        check("区间语义高亮只覆盖请求范围", 0 < len(data) < 20000, f"{len(data)} 个整数")

    c.p.kill()
    if STDERR_LINES:
        print("\n服务端 stderr（前 10 行）：")
        for l in STDERR_LINES[:10]:
            print("  " + l)
    if READ_ERRORS:
        print("\n客户端读帧异常：" + "; ".join(READ_ERRORS[:3]))
    print()
    print(f"共 {CHECKS} 项检查，失败 {len(FAILS)} 项")
    if FAILS:
        print("失败项：" + ", ".join(FAILS))
        return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception:
        traceback.print_exc()
        sys.exit(3)
