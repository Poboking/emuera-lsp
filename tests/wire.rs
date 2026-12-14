//! 线协议集成测试 —— 起**真进程**，用 `Content-Length` 帧说话。
//!
//! 为什么不用进程内 handler 测试代替：上一版最严重的问题恰好不在纯函数里，而在
//! 「协议层有没有真的把能力暴露出去、初始化能力表对不对、诊断有没有发出去」。这些只有走
//! stdio 才能证明。这里的判定口径与真实编辑器一致：发帧 → 收帧 → 看 JSON。

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Client {
    fn spawn() -> Self {
        let exe = env!("CARGO_BIN_EXE_emuera-lsp");
        let mut child = Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("起服务进程");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self { child, stdin, stdout, next_id: 1 }
    }

    fn send(&mut self, msg: Value) {
        let body = serde_json::to_vec(&msg).expect("序列化");
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len()).expect("写头");
        self.stdin.write_all(&body).expect("写体");
        self.stdin.flush().expect("flush");
    }

    fn read_msg(&mut self) -> Value {
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).expect("读头");
            assert!(n > 0, "服务端提前关闭了 stdout");
            let t = line.trim();
            if t.is_empty() {
                break;
            }
            if let Some(v) = t.strip_prefix("Content-Length:") {
                len = v.trim().parse().expect("Content-Length");
            }
        }
        let mut buf = vec![0u8; len];
        self.stdout.read_exact(&mut buf).expect("读体");
        serde_json::from_slice(&buf).expect("JSON")
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.wait_for(|m| m.get("id").map(|v| v.as_i64() == Some(id)).unwrap_or(false))
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn wait_for(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "等消息超时");
            let m = self.read_msg();
            if pred(&m) {
                return m;
            }
        }
    }

    /// 带 `initializationOptions` 的初始化（比如开 code lens）。
    fn initialize_with(&mut self, root: Option<String>, options: Value) -> Value {
        let mut params = match root {
            Some(r) => json!({ "processId": null, "capabilities": {}, "rootUri": r }),
            None => json!({ "processId": null, "capabilities": {} }),
        };
        params["initializationOptions"] = options;
        let resp = self.request("initialize", params);
        self.notify("initialized", json!({}));
        resp
    }

    fn initialize(&mut self, root: Option<String>) -> Value {
        let params = match root {
            Some(r) => json!({
                "processId": null,
                "capabilities": {},
                "rootUri": r,
            }),
            None => json!({"processId": null, "capabilities": {}}),
        };
        let resp = self.request("initialize", params);
        self.notify("initialized", json!({}));
        resp
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn temp_root(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("emuera-lsp-wire-{tag}-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn file_uri(dir: &std::path::Path, name: &str) -> String {
    let p = dir.join(name);
    let mut s = String::from("file:///");
    s.push_str(&p.to_string_lossy().replace('\\', "/"));
    s
}

#[test]
fn initialize_advertises_full_capability_set() {
    let mut c = Client::spawn();
    let root = temp_root("caps");
    let resp = c.initialize(Some(file_uri(&root, "x.ERB")));
    let caps = &resp["result"]["capabilities"];
    assert!(caps["completionProvider"].is_object(), "{caps}");
    assert!(caps["hoverProvider"].is_boolean() || caps["hoverProvider"].is_object());
    assert!(caps["definitionProvider"].is_boolean() || caps["definitionProvider"].is_object());
    assert_eq!(caps["textDocumentSync"]["change"], 2, "必须是 INCREMENTAL(2)");
    assert_eq!(caps["textDocumentSync"]["openClose"], true);
    assert!(caps["semanticTokensProvider"].is_object());
    assert!(caps["foldingRangeProvider"].is_boolean() || caps["foldingRangeProvider"].is_object());
    assert!(caps["signatureHelpProvider"].is_object());
    // pull 诊断：VS Code 走这条；老客户端仍可用 push。
    assert!(caps["diagnosticProvider"].is_object(), "{caps}");
    assert_eq!(caps["diagnosticProvider"]["interFileDependencies"], false);
    assert!(caps["renameProvider"].is_object() || caps["renameProvider"].is_boolean());
    let legend = &caps["semanticTokensProvider"]["legend"]["tokenTypes"];
    assert!(legend.as_array().map(|a| a.len()).unwrap_or(0) >= 10, "{legend}");

    // 正常关停路径
    let _ = c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
}

#[test]
fn opens_corpus_shaped_file_without_diagnostics_and_completes() {
    let mut c = Client::spawn();
    let root = temp_root("open");
    c.initialize(Some(file_uri(&root, "x.ERB")));

    let uri = file_uri(&root, "test.ERB");
    let text = "@M_TEST(ARG)\nCFLAG:0 = ARG\nLOCALS = \"x\"\nRESULT = ABS(-1)\nRETURN RESULT\n";
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}),
    );

    // 合法代码：诊断必须是一条都没有（旧版在这里会报 4 条 `=` 误报）
    let diag = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });
    let list = diag["params"]["diagnostics"].as_array().cloned().unwrap_or_default();
    assert!(list.is_empty(), "合法文件不该有诊断：{list:?}");

    // 行首补全
    let comp = c.request(
        "textDocument/completion",
        json!({"textDocument": {"uri": uri}, "position": {"line": 4, "character": 0}}),
    );
    let items = comp["result"]["items"].as_array().or_else(|| comp["result"].as_array()).cloned().unwrap_or_default();
    let labels: Vec<String> = items
        .iter()
        .filter_map(|i| i["label"].as_str().map(|s| s.to_string()))
        .collect();
    assert!(labels.iter().any(|l| l == "PRINT"), "行首应给指令：{labels:?}");
}

#[test]
fn broken_line_publishes_diagnostic_with_source() {
    let mut c = Client::spawn();
    let root = temp_root("broken");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    let uri = file_uri(&root, "broken.ERB");
    // 未闭合的 `{` 连续块：逻辑行读取器必报结构性错误
    let text = "{\nPRINT 1\n";
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}),
    );
    let diag = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });
    let list = diag["params"]["diagnostics"].as_array().cloned().unwrap_or_default();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["source"], "emuera-lsp");
    assert_eq!(list[0]["severity"], 1, "结构性错误应为 Error");
}

#[test]
fn hover_and_semantic_tokens_answer_over_wire() {
    let mut c = Client::spawn();
    let root = temp_root("sem");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    let uri = file_uri(&root, "sem.ERB");
    let text = "@F(a)\nX = ABS(a)\nRETURN X\n";
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}),
    );
    let _ = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });

    let hover = c.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": uri}, "position": {"line": 1, "character": 5}}),
    );
    let value = hover["result"]["contents"]["value"].as_str().unwrap_or("");
    assert!(value.contains("内建函数"), "悬停应给出内建函数说明：{value}");

    let tokens = c.request(
        "textDocument/semanticTokens/full",
        json!({"textDocument": {"uri": uri}}),
    );
    let data = tokens["result"]["data"].as_array().cloned().unwrap_or_default();
    assert!(!data.is_empty(), "语义高亮应有 token");

    let symbols = c.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": uri}}),
    );
    let syms = symbols["result"].as_array().cloned().unwrap_or_default();
    assert!(syms.iter().any(|s| s["name"] == "F"), "{syms:?}");
}

#[test]
fn pull_diagnostics_and_unknown_method_are_client_friendly() {
    let mut c = Client::spawn();
    let root = temp_root("pull");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    let uri = file_uri(&root, "pull.ERB");
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": "{\nPRINT 1\n"}}),
    );
    let _ = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });

    // pull 模型：结果必须与 push 一致（同一份 FileAnalysis 的投影）
    let rep = c.request("textDocument/diagnostic", json!({"textDocument": {"uri": uri}}));
    let items = rep["result"]["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "{rep}");
    assert_eq!(items[0]["source"], "emuera-lsp");

    // 未实现的方法：回 null，不回 MethodNotFound（否则客户端会刷错误）
    let unknown = c.request("textDocument/inlayHint", json!({"textDocument": {"uri": uri}, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}}));
    assert!(unknown.get("error").is_none(), "不该是错误响应：{unknown}");
    assert!(unknown["result"].is_null(), "应为 null：{unknown}");
}

#[test]
fn call_hierarchy_walks_both_directions() {
    let mut c = Client::spawn();
    let root = temp_root("callh");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    let uri = file_uri(&root, "callh.ERB");
    let text = "@CALLER\nCALL CALLEE\nRETURN\n@CALLEE\nRETURN 1\n";
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}),
    );
    let _ = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });

    // 光标在 `@CALLEE` 上 → 得到 CALLEE 这一项
    let prep = c.request(
        "textDocument/prepareCallHierarchy",
        json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 2}}),
    );
    let items = prep["result"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "{prep}");
    assert_eq!(items[0]["name"], "CALLEE");
    assert_eq!(items[0]["kind"], 12, "SymbolKind::Function = 12");

    // 谁在调 CALLEE → CALLER
    let inc = c.request("callHierarchy/incomingCalls", json!({"item": items[0]}));
    let calls = inc["result"].as_array().cloned().unwrap_or_default();
    assert_eq!(calls.len(), 1, "{inc}");
    assert_eq!(calls[0]["from"]["name"], "CALLER");
    assert_eq!(calls[0]["fromRanges"].as_array().map(|a| a.len()), Some(1));

    // CALLER 调了谁 → CALLEE
    let caller_item = json!({
        "name": "CALLER",
        "kind": 12,
        "uri": uri,
        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 7}},
        "selectionRange": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 7}},
    });
    let outg = c.request("callHierarchy/outgoingCalls", json!({"item": caller_item}));
    let outs = outg["result"].as_array().cloned().unwrap_or_default();
    assert_eq!(outs.len(), 1, "{outg}");
    assert_eq!(outs[0]["to"]["name"], "CALLEE");
}

#[test]
fn code_lens_and_semantic_delta_answer_over_wire() {
    let mut c = Client::spawn();
    let root_dir = std::path::PathBuf::from(".");
    c.initialize_with(
        Some(file_uri(&root_dir, "x.ERB")),
        json!({ "codeLens": true, "debounceMs": 20 }),
    );
    let uri = file_uri(&root_dir, "lens.ERB");
    let text = "@CALLEE\nRETURN 1\n@CALLER\nCALL CALLEE\nRETURN\n";
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}),
    );
    let _ = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });

    // code lens：`CALLER` 里有一处对 CALLEE 的调用 ⇒ CALLEE 上应有「1 处引用」
    let lens = c.request("textDocument/codeLens", json!({"textDocument": {"uri": uri}}));
    let arr = lens["result"].as_array().cloned().unwrap_or_default();
    assert_eq!(arr.len(), 2, "{lens}");
    let titles: Vec<String> = arr
        .iter()
        .filter_map(|l| l["command"]["title"].as_str().map(|s| s.to_string()))
        .collect();
    assert!(titles.iter().any(|t| t == "1 处引用"), "{titles:?}");

    // 语义高亮 delta：拿 result_id 再问一次 ⇒ 未改动应回空 edits
    let full = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    let rid = full["result"]["resultId"].as_str().unwrap_or_default().to_string();
    assert!(!rid.is_empty(), "{full}");
    let delta = c.request(
        "textDocument/semanticTokens/full/delta",
        json!({"textDocument": {"uri": uri}, "previousResultId": rid}),
    );
    assert_eq!(delta["result"]["edits"].as_array().map(|a| a.len()), Some(0), "{delta}");
}

#[test]
fn cli_self_checks_do_not_hang() {
    // 回归：早前 `--version` 会被当成「无参数」直接进 LSP 主循环，终端里表现成挂住不动，
    // 而排障说明第一句就是让用户跑它。
    let exe = env!("CARGO_BIN_EXE_emuera-lsp");
    let out = std::process::Command::new(exe)
        .arg("--version")
        .output()
        .expect("跑 --version");
    assert!(out.status.success(), "退出码 {:?}", out.status);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("emuera-lsp "), "{text}");

    let bad = std::process::Command::new(exe).arg("--bogus").output().expect("跑 --bogus");
    assert_eq!(bad.status.code(), Some(2), "未知参数应退出 2");
    assert!(String::from_utf8_lossy(&bad.stderr).contains("未知参数"));
}

#[test]
fn workspace_symbol_streams_partial_results() {
    let mut c = Client::spawn();
    let root = temp_root("wsym");
    // 让索引真的有东西：往磁盘写一个含 250 个前缀同名函数的文件
    std::fs::create_dir_all(root.join("ERB")).expect("建 ERB");
    let mut text = String::new();
    for i in 0..250 {
        text.push_str(&format!("@WSYM_FN_{i:03}\nRETURN\n"));
    }
    std::fs::write(root.join("ERB").join("many.ERB"), text.as_bytes()).expect("写文件");
    c.initialize(Some(file_uri(&root, "x.ERB")));

    // 等后台索引把这 250 个函数装进来（宽查询能查到即为就绪）
    let mut ready = false;
    for _ in 0..60 {
        let r = c.request("workspace/symbol", json!({"query": "WSYM_FN"}));
        if r["result"].as_array().map(|a| a.len()).unwrap_or(0) > 0 {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(ready, "索引未就绪");

    // 带 partialResultToken：服务端分块 `$/progress`，最终响应留空
    let id = 9001;
    c.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "workspace/symbol",
        "params": { "query": "WSYM_FN", "partialResultToken": "t1" }
    }));
    let mut chunks = 0usize;
    let mut total = 0usize;
    let resp = loop {
        let m = c.read_msg();
        if m.get("id").and_then(|v| v.as_i64()) == Some(id) {
            break m;
        }
        if m.get("method").and_then(|v| v.as_str()) == Some("$/progress") {
            chunks += 1;
            total += m["params"]["value"]["items"].as_array().map(|a| a.len()).unwrap_or(0);
        }
    };
    assert!(chunks >= 2, "应有 ≥2 块，实际 {chunks}");
    assert_eq!(total, 250, "流式总条数");
    assert_eq!(resp["result"].as_array().map(|a| a.len()), Some(0), "最终响应留空：{resp}");
}

#[test]
fn incremental_change_replaces_diagnostics() {
    let mut c = Client::spawn();
    let root = temp_root("inc");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    let uri = file_uri(&root, "inc.ERB");
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": "{\nPRINT 1\n"}}),
    );
    let first = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });
    assert_eq!(first["params"]["diagnostics"].as_array().map(|a| a.len()).unwrap_or(0), 1);

    // 补上 `}`：诊断应清空
    c.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [{
                "range": {"start": {"line": 1, "character": 7}, "end": {"line": 1, "character": 7}},
                "text": "\n}"
            }]
        }),
    );
    let second = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
            && m["params"]["version"].is_null()
    });
    let list = second["params"]["diagnostics"].as_array().cloned().unwrap_or_default();
    assert!(list.is_empty(), "闭合后应无诊断：{list:?}");
}
