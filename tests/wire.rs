//! 线协议集成测试 —— 起**真进程**，用 `Content-Length` 帧说话。
//!
//! 为什么不用进程内 handler 测试代替：上一版最严重的问题恰好不在纯函数里，而在
//! 「协议层有没有真的把能力暴露出去、初始化能力表对不对、诊断有没有发出去」。这些只有走
//! stdio 才能证明。这里的判定口径与真实编辑器一致：发帧 → 收帧 → 看 JSON。

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// 读一帧（`Content-Length` 头 + JSON 体）。失败返回原因而不是 panic —— 读线程要把原因带回主线程。
fn read_frame(stdout: &mut BufReader<ChildStdout>) -> Result<Value, String> {
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).map_err(|e| format!("读头失败：{e}"))?;
        if n == 0 {
            return Err("服务端提前关闭了 stdout".to_string());
        }
        let t = line.trim();
        if t.is_empty() {
            break;
        }
        if let Some(v) = t.strip_prefix("Content-Length:") {
            len = v.trim().parse().map_err(|e| format!("Content-Length 非法：{e}"))?;
        }
    }
    let mut buf = vec![0u8; len];
    stdout.read_exact(&mut buf).map_err(|e| format!("读体失败：{e}"))?;
    serde_json::from_slice(&buf).map_err(|e| format!("帧 JSON 非法：{e}"))
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    /// 读线程把帧推进这个通道。为什么不在 `wait_for` 里直接 `read_line`：那样服务端一旦静默
    /// （崩溃、卡在某个锁上、或压根没发这条消息），`read_line` 会一直阻塞，超时形同虚设 ——
    /// CI 上因此出现过三次「同一步挂 8 分钟到 11 小时」的事故。
    rx: Receiver<Value>,
    /// 读线程看到 EOF 或读帧出错时置位，超时报告里带上真因。
    reader_error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// 服务端 stderr 的末尾若干行：诊断「服务端静默」时这是唯一线索（不读它还会把管道写满卡死子进程）。
    stderr_tail: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    /// 收到过的 publishDiagnostics 的 URI（超时时用来判断是「没发」还是「URI 对不上」）。
    diag_uris: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// 当前在等谁（比对失败时把期望值一并打出来）。
    expect: Option<String>,
    /// 服务端 trace 文件（EMUERA_LSP_LOG）：失败时打印末尾，定位「处理到哪条消息为止」。
    trace_path: std::path::PathBuf,
    next_id: i64,
}

impl Client {
    fn spawn() -> Self {
        let exe = env!("CARGO_BIN_EXE_emuera-lsp");
        let trace_path = std::env::temp_dir().join(format!(
            "emuera-lsp-wire-trace-{}-{:?}.log",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&trace_path);
        let mut child = Command::new(exe)
            .env("EMUERA_LSP_LOG", &trace_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("起服务进程");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let stderr = child.stderr.take().expect("stderr");
        let stderr_tail = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let tail = stderr_tail.clone();
        std::thread::spawn(move || {
            // 必须持续读走 stderr：管道写满（~64 KB）会让服务端阻塞在 write 上，表现就是「静默」。
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Ok(mut q) = tail.lock() {
                    if q.len() >= 200 {
                        q.pop_front();
                    }
                    q.push_back(line);
                }
            }
        });
        let (tx, rx) = channel();
        let reader_error = std::sync::Arc::new(std::sync::Mutex::new(None));
        let err = reader_error.clone();
        std::thread::spawn(move || {
            let mut out = stdout;
            loop {
                match read_frame(&mut out) {
                    Ok(v) => {
                        if tx.send(v).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        if let Ok(mut slot) = err.lock() {
                            *slot = Some(e);
                        }
                        return;
                    }
                }
            }
        });
        Self { child, stdin, rx, reader_error, stderr_tail, diag_uris: Default::default(), expect: None, trace_path, next_id: 1 }
    }

    fn send(&mut self, msg: Value) {
        // 记下自己发出的每一条（与服务端 trace 对时间线：到底是「没发」还是「服务端没处理」）。
        {
            use std::io::Write;
            let path = format!("{}.client", self.trace_path.display());
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let label = msg
                    .get("method")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("id={}", msg.get("id").and_then(|v| v.as_i64()).unwrap_or(-1)));
                let _ = writeln!(f, "sent {label}");
            }
        }
        let body = serde_json::to_vec(&msg).expect("序列化");
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len()).expect("写头");
        self.stdin.write_all(&body).expect("写体");
        self.stdin.flush().expect("flush");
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

    fn diag_dump(&self) -> String {
        let uris = self.diag_uris.lock().map(|v| v.clone()).unwrap_or_default();
        format!("\n--- 已收到的 publishDiagnostics URI ---\n{uris:#?}")
    }

    fn trace_dump(&self) -> String {
        let text = std::fs::read_to_string(&self.trace_path).unwrap_or_default();
        if text.is_empty() {
            return format!("（服务端 trace 为空：{}）", self.trace_path.display());
        }
        let lines: Vec<&str> = text.lines().collect();
        let tail = &lines[lines.len().saturating_sub(25)..];
        let client = std::fs::read_to_string(format!("{}.client", self.trace_path.display())).unwrap_or_default();
        format!(
            "\n--- 服务端 trace 末尾 ---\n{}\n--- 测试端发出 ---\n{}",
            tail.join("\n"),
            client.trim_end()
        )
    }

    fn stderr_dump(&self) -> String {
        let q = match self.stderr_tail.lock() {
            Ok(q) => q,
            Err(_) => return "（stderr 锁中毒）".to_string(),
        };
        if q.is_empty() {
            return "（服务端 stderr 为空）".to_string();
        }
        let mut s = String::from("\n--- 服务端 stderr 末尾 ---\n");
        for line in q.iter().rev().take(20).collect::<Vec<_>>().into_iter().rev() {
            s.push_str(line);
            s.push('\n');
        }
        s
    }

    fn wait_for(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "等消息超时（30 s）\n期望={:?}{}{}{}", self.expect, self.diag_dump(), self.trace_dump(), self.stderr_dump());
            match self.rx.recv_timeout(left.min(Duration::from_millis(500))) {
                Ok(m) => {
                    if m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics") {
                        if let Ok(mut v) = self.diag_uris.lock() {
                            if v.len() < 4 {
                                // 存整段 params（截断）：URI 只是其中一项，字段名写错或大小写不同
                                // 都会让比对失败，光看 uri 值看不出来。
                                let raw = m["params"].to_string();
                                v.push(raw.chars().take(400).collect());
                            }
                        }
                    }
                    if pred(&m) {
                        return m;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(e) = self.reader_error.lock().ok().and_then(|g| g.clone()) {
                        panic!("服务端读取线程已退出：{e}\n{}", self.stderr_dump());
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let reason = self
                        .reader_error
                        .lock()
                        .ok()
                        .and_then(|g| g.clone())
                        .unwrap_or_else(|| "读线程结束（stdout 关闭）".to_string());
                    panic!("服务端没有消息了：{reason}{}{}{}", self.diag_dump(), self.trace_dump(), self.stderr_dump());
                }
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
    // 必须用 `Url::from_file_path` 构造，不能拼字符串：Linux 上路径本身以 `/` 开头，
    // `"file:///" + "/tmp/…"` 会拼成 `file:////tmp/…`（多一个斜杠），服务端发布的是
    // `file:///tmp/…`，两边永远对不上 —— 这正是 6 条测试在 Linux CI 上「等消息超时」的真因。
    let p = dir.join(name);
    lsp_types::Url::from_file_path(&p)
        .unwrap_or_else(|_| panic!("无法把路径转成 URI：{}", p.display()))
        .to_string()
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
    // 工作区级 pull 诊断（`workspace/diagnostic`）：能力必须真的暴露出去，
    // 否则 VS Code 不会去问，实现了也等于没有。
    assert_eq!(caps["diagnosticProvider"]["workspaceDiagnostics"], true, "{caps}");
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
    // 必须给**绝对**路径：`Url::from_file_path` 不接受相对路径（旧实现拼字符串，
    // 于是 `./lens.ERB` 也能凑出一个 uri，但那不是合法文件 URI）。
    let root_dir = temp_root("lens");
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
        let m = c.wait_for(|_| true);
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

/// 把 delta 的 edits 应用到扁平 u32 数组上（客户端侧的拼接逻辑，测试里模拟一遍）。
fn apply_token_edits(flat: &mut Vec<i64>, edits: &[Value]) {
    for e in edits.iter().rev() {
        let start = e["start"].as_i64().unwrap_or(0) as usize;
        let del = e["deleteCount"].as_i64().unwrap_or(0) as usize;
        let data: Vec<i64> = e["data"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
            .unwrap_or_default();
        flat.splice(start..start + del, data);
    }
}

fn flat_tokens(v: &Value) -> Vec<i64> {
    v["data"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default()
}

#[test]
fn semantic_delta_splices_back_to_full() {
    let mut c = Client::spawn();
    let root = temp_root("delta");
    c.initialize_with(Some(file_uri(&root, "x.ERB")), json!({ "debounceMs": 20 }));
    let uri = file_uri(&root, "delta.ERB");
    let mut text = String::new();
    for i in 0..40 {
        text.push_str(&format!("@FN_{i:02}\nPRINTFORML 第 {i} 行\nRETURN\n"));
    }
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}),
    );
    let _ = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });

    let full1 = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    let rid = full1["result"]["resultId"].as_str().unwrap_or_default().to_string();
    assert!(!rid.is_empty(), "{full1}");
    let mut spliced = flat_tokens(&full1["result"]);
    assert!(spliced.len() > 500, "样本太小：{}", spliced.len());

    // 插一行：只影响该行的 token
    let mut changed = String::from("@FN_NEW\nRETURN\n");
    changed.push_str(&text);
    c.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [{ "text": changed }]
        }),
    );
    let _ = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });

    let delta = c.request(
        "textDocument/semanticTokens/full/delta",
        json!({"textDocument": {"uri": uri}, "previousResultId": rid}),
    );
    let edits = delta["result"]["edits"].as_array().cloned().unwrap_or_default();
    assert_eq!(edits.len(), 1, "应为一条编辑：{delta}");
    let edited_ints: usize = edits
        .iter()
        .map(|e| e["data"].as_array().map(|a| a.len()).unwrap_or(0))
        .sum();
    apply_token_edits(&mut spliced, &edits);

    let full2 = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    let expected = flat_tokens(&full2["result"]);
    assert_eq!(spliced, expected, "delta 拼接结果必须与整篇一致");
    assert!(
        edited_ints < expected.len(),
        "增量应远小于整篇：编辑 {edited_ints} / 整篇 {}",
        expected.len()
    );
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

// ---------------------------------------------------------------------------
// 本轮修复的回归钉子（每条对应一个已确认 bug）
// ---------------------------------------------------------------------------

/// 造一个最小项目根（ERB/ + emuera.config），写入若干 ERB。
fn make_project(tag: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let root = temp_root(tag);
    let erb = root.join("ERB");
    std::fs::create_dir_all(&erb).expect("mk erb");
    std::fs::write(root.join("emuera.config"), "").expect("write config");
    for (name, body) in files {
        std::fs::write(erb.join(name), body).expect("write erb");
    }
    root
}

fn open_doc(c: &mut Client, uri: &str, text: &str) {
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": text}}),
    );
    wait_diag(c, uri);
}

fn wait_diag(c: &mut Client, uri: &str) {
    // 失败信息由 `Client::wait_for` 统一带上（含期望值、已收到的诊断 URI、trace 与 stderr）。
    c.expect = Some(uri.to_string());
    c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
            && m["params"]["uri"].as_str() == Some(uri)
    });
}

/// BUG-24：未保存编辑后 rename 只能给缓冲区位置，绝不能带出旧行号（否则写坏文件）
#[test]
fn rename_after_unsaved_edit_never_uses_stale_lines() {
    let src = "@TARGET\nRETURN\n@USER\nCALL TARGET\nRETURN\n";
    let root = make_project("dirty-rename", &[("a.ERB", src)]);
    let mut c = Client::spawn();
    let uri = file_uri(&root, "ERB/a.ERB");
    c.initialize(Some(uri.clone()));
    open_doc(&mut c, &uri, src);
    // 顶部插 3 行（不保存）：@TARGET 现在在第 3 行、CALL 在第 6 行
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
            "text": "PRINTL A\nPRINTL B\nPRINTL C\n"
        }]}),
    );
    let resp = c.request(
        "textDocument/rename",
        json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 2}, "newName": "TARGET2"}),
    );
    let changes = resp["result"]["changes"].as_object().expect("changes");
    let mut lines: Vec<u64> = Vec::new();
    for edits in changes.values() {
        for e in edits.as_array().expect("edits") {
            lines.push(e["range"]["start"]["line"].as_u64().unwrap());
        }
    }
    assert!(lines.iter().all(|l| *l >= 3), "出现旧行号的编辑（会写坏文件）：{lines:?}");
    assert!(lines.contains(&3) && lines.contains(&6), "定义与调用都要改：{lines:?}");
}

/// BUG-1：客户端 URI 拼写（小写盘符 + %3A）与索引内部拼写必须命中同一条记录，回包用客户端拼写
#[test]
fn vscode_style_uri_shares_one_index_entry() {
    let root = make_project("uri", &[("b.ERB", "@MYFUNC\nRETURN\n")]);
    let plain = file_uri(&root, "ERB/b.ERB");
    let rest = plain.strip_prefix("file:///").expect("file uri");
    let mut chars = rest.chars();
    let drive = chars.next().unwrap().to_ascii_lowercase();
    let tail: String = chars.collect();
    let vscode = format!("file:///{}{}", drive, tail.replacen(':', "%3A", 1));
    let mut c = Client::spawn();
    c.initialize(Some(plain));
    open_doc(&mut c, &vscode, "@MYFUNC\nRETURN\n");
    c.notify("textDocument/didSave", json!({"textDocument": {"uri": vscode}}));
    let resp = c.request("workspace/symbol", json!({"query": "MYFUNC"}));
    let items = resp["result"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "同一文件只能有一条符号：{items:?}");
    assert_eq!(items[0]["location"]["uri"].as_str(), Some(vscode.as_str()), "回包要用客户端拼写");
}

/// BUG-2/5：跨文件改名（元素个数不变）之后，另一个已打开文件的诊断必须重算
#[test]
fn cross_file_rename_invalidates_other_open_documents() {
    let a_src = "MYFUNC 1\n";
    let b_src = "#FUNCTION MYFUNC(a)\n@MYFUNC(a)\nRETURN a\n";
    let root = make_project("xfile", &[("a.ERB", a_src), ("b.ERB", b_src)]);
    let mut c = Client::spawn();
    let a = file_uri(&root, "ERB/a.ERB");
    let b = file_uri(&root, "ERB/b.ERB");
    c.initialize(Some(a.clone()));
    open_doc(&mut c, &a, a_src);
    open_doc(&mut c, &b, b_src);
    // 打开 a 时是干净的（MYFUNC 是已知 #FUNCTION）
    let first = c.request("textDocument/diagnostic", json!({"textDocument": {"uri": a}}));
    assert_eq!(first["result"]["items"].as_array().map(|v| v.len()), Some(0), "{first}");
    // 把 b 的函数改名后保存（方法表元素个数不变）
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": b, "version": 2},
               "contentChanges": [{"text": "#FUNCTION OTHERQ(a)\n@OTHERQ(a)\nRETURN a\n"}]}),
    );
    c.notify("textDocument/didSave", json!({"textDocument": {"uri": b}}));
    let after = c.request("textDocument/diagnostic", json!({"textDocument": {"uri": a}}));
    let items = after["result"]["items"].as_array().cloned().unwrap_or_default();
    assert!(!items.is_empty(), "改名后 a.ERB 的 MYFUNC 已不存在，诊断必须重算：{after}");
}

/// BUG-7/25：workspace/symbol 必须按名字升序（截断发生在排序之后）
#[test]
fn workspace_symbol_is_sorted() {
    let src = "@CCC\nRETURN\n@AAA\nRETURN\n@BBB\nRETURN\n";
    let root = make_project("wsym", &[("s.ERB", src)]);
    let mut c = Client::spawn();
    let uri = file_uri(&root, "ERB/s.ERB");
    c.initialize(Some(uri.clone()));
    open_doc(&mut c, &uri, src);
    let resp = c.request("workspace/symbol", json!({"query": ""}));
    let names: Vec<String> = resp["result"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|s| s["name"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(names, vec!["AAA", "BBB", "CCC"], "必须升序：{names:?}");
}

/// BUG-12：prepareRename 对无处可改的符号必须拒绝；rename 撞名必须回错误而不是静默
#[test]
fn rename_refuses_unrenamable_and_reports_collision() {
    let src = "@FOO\nRETURN\n@BAR\nRETURN\nPRINTL 1\n";
    let root = make_project("rename", &[("r.ERB", src)]);
    let mut c = Client::spawn();
    let uri = file_uri(&root, "r.ERB");
    c.initialize(Some(uri.clone()));
    open_doc(&mut c, &uri, src);
    let prep = c.request(
        "textDocument/prepareRename",
        json!({"textDocument": {"uri": uri}, "position": {"line": 4, "character": 2}}),
    );
    assert!(prep["result"].is_null(), "内建指令不该允许改名：{prep}");
    let clash = c.request(
        "textDocument/rename",
        json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 2}, "newName": "BAR"}),
    );
    assert!(clash["error"].is_object(), "撞名必须回错误：{clash}");
}

/// BUG-14：shutdown 之后的请求必须是 InvalidRequest
#[test]
fn requests_after_shutdown_are_invalid() {
    let mut c = Client::spawn();
    c.initialize(None);
    let r = c.request("shutdown", json!(null));
    assert!(r["error"].is_null(), "shutdown 本身要成功：{r}");
    let after = c.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": "file:///nope.erb"}, "position": {"line": 0, "character": 0}}),
    );
    assert_eq!(after["error"]["code"].as_i64(), Some(-32600), "{after}");
}

/// BUG-24（跨文件面）：别的文件按缓冲区刷新索引后，跳转必须跟着缓冲区走
#[test]
fn cross_file_goto_follows_buffer_after_unsaved_edit() {
    let a_src = "@G\nRETURN\n";
    let b_src = "@U\nCALL G\nRETURN\n";
    let root = make_project("gotobuf", &[("a.ERB", a_src), ("b.ERB", b_src)]);
    let mut c = Client::spawn();
    let a = file_uri(&root, "ERB/a.ERB");
    let b = file_uri(&root, "ERB/b.ERB");
    c.initialize(Some(a.clone()));
    open_doc(&mut c, &a, a_src);
    open_doc(&mut c, &b, b_src);
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": a, "version": 2}, "contentChanges": [{
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
            "text": "PRINTL 1\nPRINTL 2\nPRINTL 3\n"
        }]}),
    );
    // 等去抖诊断跑完（索引随之从缓冲区刷新）
    wait_diag(&mut c, &a);
    std::thread::sleep(Duration::from_millis(300));
    let resp = c.request(
        "textDocument/definition",
        json!({"textDocument": {"uri": b}, "position": {"line": 1, "character": 6}}),
    );
    let line = resp["result"]
        .as_array()
        .and_then(|a| a.first())
        .map(|l| l["targetRange"]["start"]["line"].as_u64().unwrap_or(999))
        .unwrap_or(999);
    assert_eq!(line, 3, "必须跳到缓冲区里的第 3 行（磁盘是第 0 行）：{resp}");
}

/// 工作区级 pull 诊断：一次问遍全部打开文档；内容没变时只回 Unchanged。
#[test]
fn workspace_diagnostic_reports_open_documents_and_honours_result_ids() {
    let broken = "ZZNOPE 1\n";
    let clean = "@OK\nRETURN\n";
    let root = make_project("wsdiag", &[("bad.ERB", broken), ("good.ERB", clean)]);
    let mut c = Client::spawn();
    let bad = file_uri(&root, "ERB/bad.ERB");
    let good = file_uri(&root, "ERB/good.ERB");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    open_doc(&mut c, &bad, broken);
    open_doc(&mut c, &good, clean);

    let first = c.request(
        "workspace/diagnostic",
        json!({"previousResultIds": [], "identifier": null}),
    );
    let items = first["result"]["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 2, "两份打开文档都要报：{first}");
    let bad_report = items
        .iter()
        .find(|r| r["uri"].as_str() == Some(bad.as_str()))
        .unwrap_or_else(|| panic!("缺少 bad.ERB 的报告：{first}"));
    let good_report = items
        .iter()
        .find(|r| r["uri"].as_str() == Some(good.as_str()))
        .unwrap_or_else(|| panic!("缺少 good.ERB 的报告：{first}"));
    assert_eq!(bad_report["kind"].as_str(), Some("full"), "{bad_report}");
    assert!(
        !bad_report["items"].as_array().cloned().unwrap_or_default().is_empty(),
        "坏行必须报诊断：{bad_report}"
    );
    assert!(
        good_report["items"].as_array().cloned().unwrap_or_default().is_empty(),
        "干净文件不该报：{good_report}"
    );

    // 把 id 原样回传 ⇒ 全部 Unchanged（省掉整份 items）
    let prev: Vec<Value> = items
        .iter()
        .map(|r| json!({"uri": r["uri"], "value": r["resultId"]}))
        .collect();
    let second = c.request("workspace/diagnostic", json!({"previousResultIds": prev}));
    let again = second["result"]["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(again.len(), 2, "{second}");
    assert!(
        again.iter().all(|r| r["kind"].as_str() == Some("unchanged")),
        "内容没变应全部 Unchanged：{second}"
    );
}

/// 单文档 pull 诊断也要回 resultId，并对 previousResultId 回 Unchanged。
#[test]
fn document_diagnostic_result_id_round_trips() {
    let src = "ZZNOPE 1\n";
    let root = make_project("docdiag", &[("a.ERB", src)]);
    let mut c = Client::spawn();
    let uri = file_uri(&root, "ERB/a.ERB");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    open_doc(&mut c, &uri, src);

    let first = c.request("textDocument/diagnostic", json!({"textDocument": {"uri": uri}}));
    assert_eq!(first["result"]["kind"].as_str(), Some("full"), "{first}");
    let id = first["result"]["resultId"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "必须回 resultId：{first}");

    let second = c.request(
        "textDocument/diagnostic",
        json!({"textDocument": {"uri": uri}, "previousResultId": id}),
    );
    assert_eq!(second["result"]["kind"].as_str(), Some("unchanged"), "{second}");
}

fn wait_index_ready(c: &mut Client) {
    c.expect = Some("window/logMessage 索引就绪".into());
    c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("window/logMessage")
            && m["params"]["message"]
                .as_str()
                .map(|s| s.contains("索引就绪"))
                .unwrap_or(false)
    });
}

/// 语义高亮 delta 必须验证客户端回传的 `previousResultId`。客户端跳过一次响应时，
/// 服务端缓存已经前进；再拿旧 resultId 请求 delta 只能回整篇，不能拼一份错基线的 edits。
#[test]
fn semantic_delta_with_stale_previous_id_returns_full_tokens() {
    let mut c = Client::spawn();
    let root = temp_root("delta-stale");
    c.initialize_with(Some(file_uri(&root, "x.ERB")), json!({ "debounceMs": 5000 }));
    let uri = file_uri(&root, "delta-stale.ERB");
    let v1 = "@F\nPRINTL 一行\nRETURN\n";
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": v1}}),
    );
    let _ = c.wait_for(|m| {
        m.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics")
    });
    let a = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    let rid1 = a["result"]["resultId"].as_str().unwrap_or_default().to_string();
    assert!(!rid1.is_empty(), "{a}");

    let v2 = format!("@F\nPRINTL 第二行\n{v1}");
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"text": v2}]}),
    );
    let b = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    let rid2 = b["result"]["resultId"].as_str().unwrap_or_default().to_string();
    assert_ne!(rid1, rid2, "内容变化后 resultId 必须变化：{b}");

    let v3 = format!("@F\nPRINTL 第三行\n{v2}");
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 3}, "contentChanges": [{"text": v3}]}),
    );
    // 客户端声称自己还拿着 rid1，而服务端缓存已经是 rid2。
    let stale = c.request(
        "textDocument/semanticTokens/full/delta",
        json!({"textDocument": {"uri": uri}, "previousResultId": rid1}),
    );
    let got = flat_tokens(&stale["result"]);
    assert!(
        stale["result"]["data"].is_array(),
        "旧 previousResultId 必须回整篇 Tokens，不能回相对缓存 rid2 的 edits：{stale}"
    );
    assert!(stale["result"].get("edits").is_none(), "{stale}");
    let full = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    assert_eq!(got, flat_tokens(&full["result"]), "整篇必须与当前全文一致");
}

/// 关闭后重开可能复用版本号；token 缓存按归一键清除，不能在另一份内容上回放旧着色。
#[test]
fn reopen_document_does_not_reuse_stale_semantic_tokens() {
    let root = temp_root("reopen-tokens");
    let mut c = Client::spawn();
    c.initialize(Some(file_uri(&root, "x.ERB")));
    let plain = file_uri(&root, "reopen.ERB");
    // 百分号编码的 `p` 经 canon（to_file_path → from_file_path）会还原成明文，
    // 这个拼写差异跨平台成立，用来钉住「按归一键清理」。
    let uri = plain.replace("reopen.ERB", "reo%70en.ERB");
    let a = "@F\nPRINTL ALPHA\nRETURN\n";
    open_doc(&mut c, &uri, a);
    let ta = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    let data_a = flat_tokens(&ta["result"]);
    assert!(!data_a.is_empty(), "{ta}");

    c.notify("textDocument/didClose", json!({"textDocument": {"uri": uri}}));
    let b = "PRINTL BETA\n";
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "erb", "version": 1, "text": b}}),
    );
    let tb = c.request("textDocument/semanticTokens/full", json!({"textDocument": {"uri": uri}}));
    let data_b = flat_tokens(&tb["result"]);
    assert_ne!(data_b, data_a, "重开后的内容不同，不能命中上一次的 token 缓存：{tb}");
    assert!(!data_b.is_empty(), "{tb}");
}

/// 已关闭文件在磁盘上被修好后：分析缓存不能回放旧内容，workspace/diagnostic 也必须
/// 明确回一份空 full 报告清掉客户端仍保留的旧诊断（只省略报告客户端不会清）。
#[test]
fn workspace_diagnostic_clears_closed_file_after_disk_fix() {
    let bad_src = "{\nPRINT 1\n";
    let root = make_project("wsdiag-closed", &[("bad.ERB", bad_src)]);
    let mut c = Client::spawn();
    c.initialize(Some(file_uri(&root, "x.ERB")));
    wait_index_ready(&mut c);

    let first = c.request(
        "workspace/diagnostic",
        json!({"previousResultIds": [], "identifier": null}),
    );
    let items = first["result"]["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "索引里有诊断的已关闭文件必须被报出：{first}");
    let report = &items[0];
    assert_eq!(report["kind"].as_str(), Some("full"), "{report}");
    assert!(
        !report["items"].as_array().cloned().unwrap_or_default().is_empty(),
        "{report}"
    );
    assert!(report["version"].is_null(), "已关闭文件不应有 LSP 版本：{report}");
    let prev_uri = report["uri"].as_str().unwrap().to_string();
    let prev_id = report["resultId"].as_str().unwrap().to_string();
    let prev = vec![json!({"uri": prev_uri, "value": prev_id})];

    // 修好磁盘文件并触发 watched-files 增量；旧分析缓存/旧 resultId 会让客户端永远停在 broken。
    std::fs::write(root.join("ERB").join("bad.ERB"), b"@OK\nRETURN\n")
        .expect("修好 bad.ERB");
    let watched_uri = file_uri(&root, "ERB/bad.ERB");
    c.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": watched_uri, "type": 2}]}),
    );

    let second = c.request(
        "workspace/diagnostic",
        json!({"previousResultIds": prev, "identifier": null}),
    );
    let items = second["result"]["items"].as_array().cloned().unwrap_or_default();
    let cleared = items
        .iter()
        .find(|r| r["uri"].as_str() == Some(prev_uri.as_str()))
        .unwrap_or_else(|| panic!("缺清零报告，客户端旧诊断会残留：{second}"));
    assert_eq!(cleared["kind"].as_str(), Some("full"), "{cleared}");
    assert_eq!(
        cleared["items"].as_array().map(|a| a.len()),
        Some(0),
        "修好后必须回空 full 报告：{cleared}"
    );
    assert!(
        cleared.get("resultId").map(|v| v.is_null()).unwrap_or(true),
        "清空报告不带 resultId，客户端才会停止回传它：{cleared}"
    );
}

/// didChange 之后、去抖诊断刷新索引之前，references 仍只能看当前缓冲区，
/// 不能吐出索引里还没刷掉的旧调用点。
#[test]
fn references_before_debounce_flush_use_current_buffer() {
    let src = "@F\nCALL F\nRETURN\n";
    let root = make_project("refs-stale", &[("a.ERB", src)]);
    let mut c = Client::spawn();
    let uri = file_uri(&root, "ERB/a.ERB");
    c.initialize_with(
        Some(file_uri(&root, "x.ERB")),
        json!({"debounceMs": 5000}),
    );
    wait_index_ready(&mut c);
    open_doc(&mut c, &uri, src);
    // 去抖尚未到期：缓冲区删掉 CALL F，索引里仍有旧调用。
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2},
               "contentChanges": [{"text": "@F\nRETURN\n"}]}),
    );
    let refs = c.request(
        "textDocument/references",
        json!({"textDocument": {"uri": uri},
               "position": {"line": 0, "character": 1},
               "context": {"includeDeclaration": false}}),
    );
    let arr = refs["result"].as_array().cloned().unwrap_or_default();
    assert!(arr.is_empty(), "缓冲区里已无调用，返回旧索引位置会改错代码：{refs}");
}

/// 关闭未保存的修改后，索引必须切回磁盘内容：未保存的 #FUNCTION 改名不能继续影响别的文件。
#[test]
fn closing_unsaved_document_restores_index_from_disk() {
    let disk_b = "#FUNCTION ORIGINAL(a)\n@ORIGINAL(a)\nRETURN a\n";
    let unsaved_b = "#FUNCTION RENAMED(a)\n@RENAMED(a)\nRETURN a\n";
    let a_src = "ORIGINAL 1\n";
    let root = make_project("close-disk", &[("a.ERB", a_src), ("b.ERB", disk_b)]);
    let mut c = Client::spawn();
    let a = file_uri(&root, "ERB/a.ERB");
    let b = file_uri(&root, "ERB/b.ERB");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    wait_index_ready(&mut c);

    open_doc(&mut c, &b, unsaved_b);
    open_doc(&mut c, &a, a_src);
    let while_open = c.request("textDocument/diagnostic", json!({"textDocument": {"uri": a}}));
    let n_open = while_open["result"]["items"].as_array().map(|v| v.len()).unwrap_or(0);
    assert!(n_open > 0, "b 的未保存改名后 ORIGINAL 不再存在：{while_open}");

    // 不给 didSave，直接关闭：磁盘上 b.ERB 仍是 ORIGINAL。
    c.notify("textDocument/didClose", json!({"textDocument": {"uri": b}}));
    let after_close = c.request("textDocument/diagnostic", json!({"textDocument": {"uri": a}}));
    let n_close = after_close["result"]["items"].as_array().map(|v| v.len()).unwrap_or(0);
    assert_eq!(
        n_close, 0,
        "关闭未保存文档后索引应回到磁盘的 ORIGINAL，a.ERB 诊断必须消失：{after_close}"
    );
}

/// `.erd` 是关键字表，不是 ERB 源文件：watched-files 变更必须重载项目上下文，
/// 既刷新 `FAMILY:KEYWORD` 补全，也不能把 ERD 内容当函数塞进符号索引。
#[test]
fn erd_change_reloads_context_and_never_pollutes_symbol_index() {
    let root = make_project("erd-watch", &[("a.ERB", "@MAIN\nRETURN\n")]);
    let erd_path = root.join("ERB").join("MY_TABLE.ERD");
    std::fs::write(&erd_path, b"0,OLDKEY\n").expect("write erd");
    let mut c = Client::spawn();
    let a = file_uri(&root, "ERB/a.ERB");
    c.initialize(Some(a.clone()));
    wait_index_ready(&mut c);
    open_doc(&mut c, &a, "@MAIN\nPRINTL MY_TABLE:");

    std::fs::write(&erd_path, b"0,NEWKEY\n@NOT_A_FUNCTION\nRETURN\n").expect("update erd");
    c.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": file_uri(&root, "ERB/MY_TABLE.ERD"), "type": 2}]}),
    );

    let mut saw_new_keyword = false;
    for _ in 0..80 {
        let comp = c.request(
            "textDocument/completion",
            json!({"textDocument": {"uri": a}, "position": {"line": 1, "character": 16}}),
        );
        let labels: Vec<String> = comp["result"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|i| i["label"].as_str().map(|s| s.to_string()))
            .collect();
        if labels.iter().any(|l| l == "NEWKEY") {
            saw_new_keyword = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(saw_new_keyword, "ERD 变更后应当重载关键字表并出现 NEWKEY");

    wait_index_ready(&mut c);
    let sym = c.request("workspace/symbol", json!({"query": "NOT_A_FUNCTION"}));
    let hits = sym["result"].as_array().cloned().unwrap_or_default();
    assert!(hits.is_empty(), "ERD 文件内容绝不能进 ERB 符号索引：{sym}");
}

/// 变量声明的结构化视图：补全 detail 与悬停都要带上 `#DIM` 家族与修饰符。
#[test]
fn variable_completion_and_hover_show_dim_family_and_modifiers() {
    let erh = "#DIM SAVEDATA GOLD, 5\n";
    let src = "@T\nPRINTL GOLD\nRETURN\n";
    let root = make_project("dimview", &[("vars.erh", erh), ("a.ERB", src)]);
    let mut c = Client::spawn();
    let uri = file_uri(&root, "ERB/a.ERB");
    c.initialize(Some(file_uri(&root, "x.ERB")));
    open_doc(&mut c, &uri, src);

    // 等索引把 .erh 收进来（didOpen 之后 indexer 才把全局变量灌进去）
    let mut detail = String::new();
    for _ in 0..60 {
        let comp = c.request(
            "textDocument/completion",
            json!({"textDocument": {"uri": uri}, "position": {"line": 1, "character": 8}}),
        );
        let items = comp["result"]["items"]
            .as_array()
            .or_else(|| comp["result"].as_array())
            .cloned()
            .unwrap_or_default();
        if let Some(it) = items.iter().find(|i| i["label"].as_str() == Some("GOLD")) {
            detail = it["detail"].as_str().unwrap_or_default().to_string();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        detail.contains("SAVEDATA") && detail.contains("GOLD"),
        "补全 detail 要带修饰符与名字：{detail:?}"
    );

    let hover = c.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": uri}, "position": {"line": 1, "character": 10}}),
    );
    let text = hover["result"]["contents"]["value"].as_str().unwrap_or_default();
    assert!(
        text.contains("SAVEDATA") && text.contains("全局变量"),
        "悬停要说明是全局变量且带修饰符：{text:?}"
    );
}
