//! LSP 主循环 —— 单线程状态机 + 后台索引线程 + 去抖诊断。
//!
//! 为什么不用 `tower-lsp`：它的 `LanguageServer` trait 把每个请求塞进自己的线程池，我们拿不到
//! 请求取消、也没法把「编辑 → 去抖 → 诊断」这条时序握在手里。这里用 rust-analyzer 同款
//! `lsp-server` 传输层，主循环自己调度的好处是：
//! - **去抖**：连续按键只在最后一个事件后 `debounce_ms` 才跑诊断（默认 120 ms）；
//! - **取消**：文档版本一变，上一轮的诊断结果直接丢弃（版本号即令牌）；
//! - **不阻塞**：项目索引在后台线程建，建完热替换；期间编辑器照常可用。
//!
//! 所有 handler 都是纯函数（[`crate::features`]），本文件只做「取快照 → 调 handler → 回包」。

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::{
    CallHierarchyIncomingCallsParams, CallHierarchyOutgoingCallsParams, CallHierarchyPrepareParams,
    CodeLens, CodeLensParams, CompletionParams, DidChangeTextDocumentParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, DidSaveTextDocumentParams, DocumentHighlightParams,
    DocumentDiagnosticParams, WorkspaceDiagnosticParams, WorkspaceDiagnosticReport,
    WorkspaceDocumentDiagnosticReport, WorkspaceFullDocumentDiagnosticReport,
    WorkspaceUnchangedDocumentDiagnosticReport, PreviousResultId,
    DocumentDiagnosticReportKind, DocumentSymbolParams, DocumentSymbolResponse, FoldingRangeParams,
    FullDocumentDiagnosticReport, GotoDefinitionParams,
    HoverParams, InitializeParams, InitializeResult, NumberOrString, Position, ProgressParams, ProgressParamsValue, SymbolInformation,
    PublishDiagnosticsParams,
    ReferenceParams, RenameParams, SelectionRange, SelectionRangeParams, SemanticTokensParams,
    SemanticTokensDelta, SemanticTokensDeltaParams, SemanticTokensFullDeltaResult,
    SemanticTokensRangeParams, SemanticTokensResult, ServerCapabilities, ServerInfo, SignatureHelpParams,
    TextDocumentPositionParams, Url, WorkDoneProgress, WorkDoneProgressBegin, WorkDoneProgressEnd,
    WorkDoneProgressReport, WorkspaceSymbolParams,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::RwLock;

use crate::analyze::AnalysisCache;
use crate::doc::{DocStore, Document};
use crate::features::{actions, completion, hover, nav, semantic, Ctx};
use crate::lang::index::SymbolIndex;
use crate::lang::lex::FileAnalysis;
use crate::lang::LangHost;
use crate::{SERVER_NAME, SERVER_VERSION};

/// 编辑器事件（LSP 消息之外的内部事件）。
enum Event {
    /// 一条 LSP 消息
    Lsp(Message),
    /// 后台索引建好
    Index(Box<SymbolIndex>),
    /// 后台索引进度
    IndexProgress(usize, usize),
}

/// 语义高亮缓存条目：同一「文档版本 + 项目代数 + 索引规模」下，整篇编码结果可直接复用。
///
/// 为什么值得缓存：508 行的文件一次 `semantic::full` 要重跑分词 + 分类 + 编码，而 VS Code 会在
/// 光标移动、滚动、主题切换时反复请求 `semanticTokens/full`（结果集与上一次完全相同）。
struct TokenCache {
    version: i32,
    /// 语义代际（索引方法表 + 项目上下文）。内容一变就换键 ——
    /// 旧实现用 `(files, definitions)` 两个计数，改名/换实现在计数不变时返回陈旧着色。
    epoch: u64,
    /// 内容指纹：版本号可能在关闭/重开后复用，不能单独当内容判据。
    fingerprint: u64,
    /// 给客户端回传的 `result_id`（delta 请求会带回来）
    id: String,
    data: Arc<Vec<lsp_types::SemanticToken>>,
}

/// 服务端阶段（协议严格性：shutdown 之后只接受 exit）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Shutdown,
}

struct World {
    sender: Sender<Message>,
    /// 内部事件通道（后台索引回灌）
    event_tx: Sender<Event>,
    host: Arc<LangHost>,
    docs: DocStore,
    cache: AnalysisCache,
    index: Arc<RwLock<SymbolIndex>>,
    dirty: FxHashSet<Url>,
    diag_due: Option<Instant>,
    debounce: Duration,
    root: Option<PathBuf>,
    index_inflight: bool,
    shutdown: bool,
    /// 语义高亮缓存（按 URL 存一份最新版本）
    tokens: FxHashMap<Url, TokenCache>,
    /// 客户端名（`InitializeParams.client_info.name`）：用来决定是否提供 VS Code 专属命令的 code lens
    client_name: String,
    /// 是否提供 code lens（VS Code 或客户端显式开）
    code_lens: bool,
    /// 索引进度令牌（`window/workDoneProgress/create` 之后用它发 `$/progress`）
    progress_token: Option<String>,
    /// 阶段：shutdown 之后请求一律 InvalidRequest
    phase: Phase,
    /// 索引重建期间又收到变更：结束后必须再扫一遍（旧实现直接丢弃那次变更）
    reindex_pending: bool,
}

/// 入口：跑 stdio 服务直到 `exit`。
pub fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (connection, io_threads) = Connection::stdio();
    let (id, init_value) = connection.initialize_start()?;
    let init: InitializeParams = serde_json::from_value(init_value)?;

    let root = resolve_root(&init);
    let host = Arc::new(match &root {
        Some(r) => LangHost::with_project(r),
        None => LangHost::without_project(),
    });
    let debounce = Duration::from_millis(settings_debounce(&init));

    let client_name = init
        .client_info
        .as_ref()
        .map(|c| c.name.clone())
        .unwrap_or_default();
    let code_lens_opt = init
        .initialization_options
        .as_ref()
        .and_then(|o| o.get("codeLens"))
        .and_then(|v| v.as_bool());
    let code_lens = code_lens_opt.unwrap_or_else(|| client_name.contains("Visual Studio Code"));
    // 客户端支持 `window/workDoneProgress` 才发进度条（否则只发日志，避免未知令牌被拒）。
    let progress_ok = init
        .capabilities
        .window
        .as_ref()
        .and_then(|w| w.work_done_progress)
        .unwrap_or(false);

    let result = InitializeResult {
        capabilities: capabilities(code_lens),
        server_info: Some(ServerInfo {
            name: SERVER_NAME.to_string(),
            version: Some(SERVER_VERSION.to_string()),
        }),
    };
    connection.initialize_finish(id, serde_json::to_value(result)?)?;

    let (tx, rx) = unbounded::<Event>();
    spawn_lsp_reader(connection.receiver.clone(), tx.clone());

    let mut world = World {
        sender: connection.sender.clone(),
        event_tx: tx.clone(),
        host: host.clone(),
        docs: DocStore::default(),
        cache: AnalysisCache::default(),
        index: Arc::new(RwLock::new(SymbolIndex::empty())),
        dirty: FxHashSet::default(),
        diag_due: None,
        debounce,
        root: root.clone(),
        index_inflight: false,
        shutdown: false,
        tokens: FxHashMap::default(),
        client_name,
        code_lens,
        progress_token: progress_ok.then(|| PROGRESS_TOKEN.to_string()),
        phase: Phase::Running,
        reindex_pending: false,
    };

    if let Some(r) = &root {
        log_message(
            &world.sender,
            lsp_types::MessageType::INFO,
            &format!(
                "{SERVER_NAME} {SERVER_VERSION} 启动 · {} · {} · 客户端 {}",
                r.display(),
                host.lexer_note(),
                if world.client_name.is_empty() { "未声明" } else { &world.client_name }
            ),
        );
        if let Some(tok) = world.progress_token.clone() {
            create_progress(&world.sender, &tok);
            send_progress(
                &world.sender,
                &tok,
                WorkDoneProgress::Begin(WorkDoneProgressBegin {
                    title: "索引 ERB 项目".to_string(),
                    cancellable: Some(false),
                    message: Some("扫描文件…".to_string()),
                    percentage: Some(0),
                }),
            );
        }
        spawn_indexer(host.clone(), r.clone(), tx.clone(), world.sender.clone());
        world.index_inflight = true;
    } else {
        log_message(
            &world.sender,
            lsp_types::MessageType::INFO,
            &format!("{SERVER_NAME} {SERVER_VERSION} 启动 · 未找到项目根（ERB/ 或 CSV/）"),
        );
    }

    loop {
        let timeout = world.diag_due.map(|d| d.saturating_duration_since(Instant::now()));
        trace_msg(&format!("loop 等事件 timeout={:?} dirty={}", timeout, world.dirty.len()));
        let ev = match timeout {
            Some(t) => match rx.recv_timeout(t) {
                Ok(e) => Some(e),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(e) => Some(e),
                Err(_) => break,
            },
        };

        match ev {
            Some(Event::Lsp(msg)) => {
                if !handle_message(&mut world, msg) {
                    break;
                }
            }
            Some(Event::IndexProgress(done, total)) => {
                // 进度条按 ~1% 或每 128 个文件刷新一次；日志只在结束时打一条（免得刷屏）。
                if let Some(tok) = world.progress_token.clone() {
                    let step = (total / 100).max(128);
                    if done == total || done % step == 0 {
                        let pct = ((done * 100) / total.max(1)) as u32;
                        send_progress(
                            &world.sender,
                            &tok,
                            WorkDoneProgress::Report(WorkDoneProgressReport {
                                cancellable: Some(false),
                                message: Some(format!("{done}/{total} 文件")),
                                percentage: Some(pct),
                            }),
                        );
                    }
                } else if done == total || done % 1024 == 0 {
                    log_message(
                        &world.sender,
                        lsp_types::MessageType::INFO,
                        &format!("索引进度 {done}/{total}"),
                    );
                }
            }
            Some(Event::Index(idx)) => {
                let stats = idx.stats();
                trace_msg(&format!("← index ready {} 文件", stats.files));
                *world.index.write().unwrap() = *idx;
                world.index_inflight = false;
                // 用户方法表变了 ⇒ 全部打开的文档要重算（诊断口径随之变）。
                world.cache.clear();
                for doc in world.docs.iter() {
                    world.dirty.insert(doc.uri.clone());
                }
                world.diag_due = Some(Instant::now());
                if let Some(tok) = world.progress_token.clone() {
                    send_progress(
                        &world.sender,
                        &tok,
                        WorkDoneProgress::End(WorkDoneProgressEnd {
                            message: Some(format!(
                                "{} 文件 · {} 条定义 · {} 个调用点",
                                stats.files, stats.definitions, stats.calls
                            )),
                        }),
                    );
                }
                // 重建期间被合并掉的请求在这里补跑。
                if world.reindex_pending {
                    world.reindex_pending = false;
                    if let Some(root) = world.root.clone() {
                        rebuild_index(&mut world, root);
                    }
                }
                log_message(
                    &world.sender,
                    lsp_types::MessageType::INFO,
                    &format!(
                        "索引就绪：{} 个文件 · {} 条定义 · {} 个用户函数",
                        stats.files, stats.definitions, stats.user_methods
                    ),
                );
            }
            None => {}
        }

        if world.shutdown {
            break;
        }
        // 去抖到期：跑脏文档的诊断
        if world.diag_due.map(|d| Instant::now() >= d).unwrap_or(false) {
            flush_diagnostics(&mut world);
        }
    }

    drop(world.sender);
    io_threads.join()?;
    Ok(())
}

/// 语义代际：索引方法表内容 + 项目上下文。所有「依赖其它文件的分析结果」的缓存都用它当键。
fn semantic_epoch(index_epoch: u64, host_generation: u64) -> u64 {
    index_epoch.wrapping_mul(1_000_003).wrapping_add(host_generation)
}

/// 语义高亮的 resultId：版本 / 语义代际 / 内容指纹。版本号与内容指纹缺一不可 ——
/// 关闭后重开可能复用版本号，而文档内容已经不同。
fn token_result_id(doc: &Document, epoch: u64) -> String {
    format!("{}:{}:{:x}", doc.version, epoch, doc.fingerprint)
}

fn capabilities(code_lens: bool) -> ServerCapabilities {
    use lsp_types::*;
    ServerCapabilities {
        position_encoding: Some(PositionEncodingKind::UTF16),
        text_document_sync: Some(TextDocumentSyncCapability::Options(TextDocumentSyncOptions {
            open_close: Some(true),
            change: Some(TextDocumentSyncKind::INCREMENTAL),
            save: Some(TextDocumentSyncSaveOptions::Supported(true)),
            ..Default::default()
        })),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![
                "@".into(), "#".into(), ":".into(), "%".into(), "$".into(), " ".into(),
            ]),
            resolve_provider: Some(false),
            ..Default::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            retrigger_characters: Some(vec![",".into()]),
            ..Default::default()
        }),
        semantic_tokens_provider: Some(
            SemanticTokensServerCapabilities::SemanticTokensOptions(SemanticTokensOptions {
                legend: semantic::legend(),
                full: Some(SemanticTokensFullOptions::Delta { delta: Some(true) }),
                // 支持按区间拉取：大文件（52k 行 ≈ 64 万 token）滚动时不至于整篇传。
                range: Some(true),
                ..Default::default()
            }),
        ),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        // 调用层级：ERB 有 12 万个函数，「谁在调我 / 我调了谁」是最常用的导航动作。
        call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
        // code lens 依赖客户端认识 `editor.action.showReferences`，因此按客户端开（见 `World::code_lens`）。
        code_lens_provider: code_lens.then(|| CodeLensOptions { resolve_provider: Some(false) }),
        // pull 诊断：VS Code 在服务端声明本能力后会用 `textDocument/diagnostic` 拉取，
        // 比 push 更贴合它的「按需刷新」模型（push 仍保留，老客户端照常可用）。
        diagnostic_provider: Some(DiagnosticServerCapabilities::Options(DiagnosticOptions {
            identifier: Some(SERVER_NAME.to_string()),
            inter_file_dependencies: false,
            // 工作区级 pull 诊断：客户端一次问遍全项目（workspace/diagnostic），previousResultIds 变化时只回变更面。
            workspace_diagnostics: true,
            work_done_progress_options: Default::default(),
        })),
        workspace: Some(WorkspaceServerCapabilities {
            workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                supported: Some(true),
                change_notifications: Some(OneOf::Left(true)),
            }),
            file_operations: None,
        }),
        ..Default::default()
    }
}

fn resolve_root(init: &InitializeParams) -> Option<PathBuf> {
    if let Some(folders) = &init.workspace_folders {
        for f in folders {
            if let Ok(p) = f.uri.to_file_path() {
                if let Some(root) = crate::lang::config::ProjectConfig::detect(&p) {
                    return Some(root);
                }
            }
        }
    }
    // `root_uri` 在 LSP 3.17 起被 `workspaceFolders` 取代（lsp-types 标 deprecated），但仍有大量
    // 客户端只发它 —— 保留这条兜底，并在类型层面显式允许。
    #[allow(deprecated)]
    let root = init.root_uri.as_ref()?;
    let p = root.to_file_path().ok()?;
    crate::lang::config::ProjectConfig::detect(&p)
}

fn settings_debounce(init: &InitializeParams) -> u64 {
    init.initialization_options
        .as_ref()
        .and_then(|o| o.get("debounceMs"))
        .and_then(|v| v.as_u64())
        .unwrap_or(120)
        .clamp(10, 2000)
}

fn spawn_lsp_reader(rx: Receiver<Message>, tx: Sender<Event>) {
    std::thread::Builder::new()
        .name("lsp-reader".into())
        .spawn(move || {
            for msg in rx {
                if tx.send(Event::Lsp(msg)).is_err() {
                    break;
                }
            }
        })
        .expect("spawn lsp-reader");
}

/// 索引进度令牌（客户端侧只需唯一即可）。
const PROGRESS_TOKEN: &str = "emuera-lsp/index";

/// `window/workDoneProgress/create`：推荐先建令牌再用它发 `$/progress`。
/// 回执会作为无主 `Response` 到主循环并被丢弃 —— 我们不等它。
fn create_progress(sender: &Sender<Message>, token: &str) {
    let req = Request {
        id: RequestId::from(format!("{token}#create")),
        method: "window/workDoneProgress/create".to_string(),
        params: serde_json::json!({ "token": token }),
    };
    let _ = sender.send(Message::Request(req));
}

fn send_progress(sender: &Sender<Message>, token: &str, value: WorkDoneProgress) {
    let params = ProgressParams {
        token: NumberOrString::String(token.to_string()),
        value: ProgressParamsValue::WorkDone(value),
    };
    if let Ok(p) = serde_json::to_value(params) {
        let _ = sender.send(Message::Notification(Notification {
            method: "$/progress".to_string(),
            params: p,
        }));
    }
}

fn spawn_indexer(host: Arc<LangHost>, root: PathBuf, tx: Sender<Event>, sender: Sender<Message>) {
    std::thread::Builder::new()
        .name("indexer".into())
        .spawn(move || {
            let (ptx, prx) = bounded::<(usize, usize)>(64);
            let txc = tx.clone();
            let fwd = std::thread::spawn(move || {
                for (done, total) in prx {
                    if txc.send(Event::IndexProgress(done, total)).is_err() {
                        break;
                    }
                }
            });
            let idx = {
                let report = |done: usize, total: usize| {
                    let _ = ptx.send((done, total));
                };
                SymbolIndex::build(&host, &root, &report)
            };
            drop(ptx);
            let _ = fwd.join();
            let _ = sender;
            let _ = tx.send(Event::Index(Box::new(idx)));
        })
        .expect("spawn indexer");
}

// ---------------------------------------------------------------------------
// 消息分发
// ---------------------------------------------------------------------------

/// 返回 `false` 表示收到 `exit`，主循环该收工。
fn handle_message(world: &mut World, msg: Message) -> bool {
    match &msg {
        Message::Request(r) => trace_msg(&format!("→ req {}", r.method)),
        Message::Notification(n) => trace_msg(&format!("→ note {}", n.method)),
        Message::Response(_) => {}
    }
    match msg {
        Message::Request(req) => {
            if req.method == "shutdown" {
                respond(world, req.id, serde_json::Value::Null);
                // 真退出由 exit 通知决定；但 shutdown 之后一切请求都必须 InvalidRequest。
                world.phase = Phase::Shutdown;
                return true;
            }
            if world.phase == Phase::Shutdown {
                respond_err(
                    world,
                    req.id,
                    ErrorCode::InvalidRequest as i32,
                    "服务已 shutdown，只接受 exit".into(),
                );
                return true;
            }
            // 二次 initialize 是非法序列（第一次已被 initialize_start 消费）。
            if req.method == "initialize" {
                respond_err(
                    world,
                    req.id,
                    ErrorCode::InvalidRequest as i32,
                    "initialize 已调用过".into(),
                );
                return true;
            }
            handle_request(world, req);
            true
        }
        Message::Notification(note) => {
            if note.method == "exit" {
                world.shutdown = true;
                return false;
            }
            handle_notification(world, note);
            true
        }
        Message::Response(_) => true,
    }
}

fn handle_request(world: &mut World, req: Request) {
    let method = req.method.clone();
    let id = req.id.clone();
    let params = req.params;

    // 每个请求都可能 panic（不该发生，但 LSP 语境下让整个服务挂掉更糟）；
    // 用 catch_unwind 兜住并回错误，编辑器保持可用。
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| dispatch_request(world, &method, params)));

    match result {
        Ok(Ok(value)) => respond(world, id, value),
        Ok(Err(err)) => respond_err(world, id, err.0, err.1),
        Err(panic) => {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            log_message(&world.sender, lsp_types::MessageType::ERROR, &format!("{method} panic: {msg}"));
            respond_err(world, id, ErrorCode::InternalError as i32, msg);
        }
    }
}

type RpcResult = Result<serde_json::Value, (i32, String)>;

fn dispatch_request(world: &mut World, method: &str, params: serde_json::Value) -> RpcResult {
    match method {
        "textDocument/completion" => {
            let p: CompletionParams = parse(params)?;
            with_ctx(world, &p.text_document_position.text_document.uri, |ctx| {
                completion::completion(ctx, p.text_document_position.position)
            })
        }
        "textDocument/hover" => {
            let p: HoverParams = parse(params)?;
            with_ctx(world, &p.text_document_position_params.text_document.uri, |ctx| {
                hover::hover(ctx, p.text_document_position_params.position)
            })
        }
        "textDocument/signatureHelp" => {
            let p: SignatureHelpParams = parse(params)?;
            with_ctx(world, &p.text_document_position_params.text_document.uri, |ctx| {
                completion::signature_help(ctx, p.text_document_position_params.position)
            })
        }
        "textDocument/definition" => {
            let p: GotoDefinitionParams = parse(params)?;
            with_ctx(world, &p.text_document_position_params.text_document.uri, |ctx| {
                nav::definition(ctx, p.text_document_position_params.position)
            })
        }
        "textDocument/references" => {
            let p: ReferenceParams = parse(params)?;
            with_ctx(world, &p.text_document_position.text_document.uri, |ctx| {
                nav::references(ctx, p.text_document_position.position, p.context.include_declaration)
            })
        }
        "textDocument/documentHighlight" => {
            let p: DocumentHighlightParams = parse(params)?;
            with_ctx(world, &p.text_document_position_params.text_document.uri, |ctx| {
                nav::document_highlight(ctx, p.text_document_position_params.position)
            })
        }
        "textDocument/prepareRename" => {
            let p: TextDocumentPositionParams = parse(params)?;
            with_ctx(world, &p.text_document.uri, |ctx| nav::prepare_rename(ctx, p.position))
        }
        "textDocument/rename" => {
            let p: RenameParams = parse(params)?;
            let (doc, analysis) = snapshot(world, &p.text_document_position.text_document.uri)?;
            let index = world.index.read().unwrap();
            let ctx = Ctx::new(&world.host, &index, &doc, &analysis);
            match nav::rename(&ctx, p.text_document_position.position, &p.new_name) {
                Ok(edit) => to_value(edit),
                // 拒绝理由要能被用户看见（VSCode 弹错误）。
                // 旧实现回 null：弹了输入框、回车、什么都没发生、也没有解释。
                Err(msg) => Err((ErrorCode::InvalidRequest as i32, msg)),
            }
        }
        "textDocument/documentSymbol" => {
            let p: DocumentSymbolParams = parse(params)?;
            with_ctx(world, &p.text_document.uri, |ctx| {
                DocumentSymbolResponse::Nested(nav::document_symbols(ctx))
            })
        }
        "workspace/symbol" => {
            let p: WorkspaceSymbolParams = parse(params)?;
            let empty = Document::new(
                Url::parse("file:///__none__.erb")
                    .map_err(|e| (ErrorCode::InternalError as i32, e.to_string()))?,
                0,
                "erb".into(),
                String::new(),
            );
            let analysis = FileAnalysis::default();
            let partial = p.partial_result_params.partial_result_token.clone();
            let index = world.index.read().unwrap();
            let ctx = Ctx::new(&world.host, &index, &empty, &analysis);
            // 客户端给了 `partialResultToken` ⇒ 分块流式回（每块 200 条，最多 2,000 条），
            // 最终响应留空。这样宽查询（`M_KOJO_K1` 命中上万）不会被 200 条硬截断。
            match partial {
                Some(token) => {
                    // 上限随查询长度放宽：VS Code 的符号选择器每个按键都会问一次，
                    // 1 个字符就回 2,000 条要 ~460 ms（实测），会明显卡手。
                    let cap = match p.query.trim().chars().count() {
                        0 | 1 => 200,
                        2 => 800,
                        _ => 2000,
                    };
                    let all = nav::workspace_symbols_with_limit(&ctx, &p.query, cap);
                    drop(index);
                    for chunk in all.chunks(200) {
                        let items = serde_json::to_value(chunk).unwrap_or(serde_json::Value::Null);
                        let params = serde_json::json!({ "token": token, "value": { "items": items } });
                        let _ = world.sender.send(Message::Notification(Notification {
                            method: "$/progress".to_string(),
                            params,
                        }));
                    }
                    to_value(Vec::<SymbolInformation>::new())
                }
                None => to_value(nav::workspace_symbols(&ctx, &p.query)),
            }
        }
        "textDocument/semanticTokens/full" => {
            let p: SemanticTokensParams = parse(params)?;
            let uri = p.text_document.uri.clone();
            let (doc, analysis) = snapshot(world, &uri)?;
            let index = world.index.read().unwrap();
            let epoch = semantic_epoch(index.epoch(), world.host.generation);
            let id = token_result_id(&doc, epoch);
            let key = crate::lang::index::canon(&uri);
            if let Some(e) = world.tokens.get(&key) {
                if e.version == doc.version
                    && e.epoch == epoch
                    && e.fingerprint == doc.fingerprint
                {
                    let data = (*e.data).clone();
                    let id = e.id.clone();
                    drop(index);
                    return to_value(SemanticTokensResult::Tokens(lsp_types::SemanticTokens {
                        result_id: Some(id),
                        data,
                    }));
                }
            }
            let ctx = Ctx::new(&world.host, &index, &doc, &analysis);
            let tokens = semantic::full_with_id(&ctx, id.clone());
            drop(index);
            world.tokens.insert(
                key,
                TokenCache {
                    version: doc.version,
                    epoch,
                    fingerprint: doc.fingerprint,
                    id: id.clone(),
                    data: Arc::new(tokens.data.clone()),
                },
            );
            to_value(SemanticTokensResult::Tokens(tokens))
        }
        "textDocument/semanticTokens/full/delta" => {
            let p: SemanticTokensDeltaParams = parse(params)?;
            let uri = p.text_document.uri.clone();
            let prev = p.previous_result_id.clone();
            let (doc, analysis) = snapshot(world, &uri)?;
            let index = world.index.read().unwrap();
            let epoch = semantic_epoch(index.epoch(), world.host.generation);
            let key = crate::lang::index::canon(&uri);

            // 命中缓存且客户端手里的 result_id 就是它 ⇒ 整篇一模一样，回空 edits（省一个数量级带宽）。
            if let Some(e) = world.tokens.get(&key) {
                if e.version == doc.version
                    && e.epoch == epoch
                    && e.fingerprint == doc.fingerprint
                    && e.id == prev
                {
                    let id = e.id.clone();
                    drop(index);
                    return to_value(SemanticTokensFullDeltaResult::TokensDelta(SemanticTokensDelta {
                        result_id: Some(id),
                        edits: Vec::new(),
                    }));
                }
            }
            // 有旧数据 ⇒ 算真正的增量（公共前缀/后缀 + 中间整体替换），客户端拼一下就是整篇。
            // 只有缓存里的 id 与客户端回传的 previousResultId 是同一个结果，才能拿它当基线；
            // 否则客户端手里是另一版 token，拼我们的 edits 会得到两份 ToC 的混合体。
            // 没有可对上的旧数据（首次请求、缓存被清、客户端跳过了一次响应）⇒ 回整篇。
            let id = token_result_id(&doc, epoch);
            let previous = world
                .tokens
                .get(&key)
                .filter(|e| e.id == prev)
                .map(|e| e.data.clone());
            trace_msg(&format!(
                "delta key={key} prev_id={prev:?} cached_id={:?} cached_tokens={:?} 新 id={id}",
                world.tokens.get(&key).map(|e| e.id.clone()),
                previous.as_ref().map(|d| d.len())
            ));
            let ctx = Ctx::new(&world.host, &index, &doc, &analysis);
            let tokens = semantic::full_with_id(&ctx, id.clone());
            drop(index);
            let edits = previous
                .as_deref()
                .map(|old| semantic::delta_edits(old, &tokens.data))
                .filter(|e| !e.is_empty());
            world.tokens.insert(
                key,
                TokenCache {
                    version: doc.version,
                    epoch,
                    fingerprint: doc.fingerprint,
                    id: id.clone(),
                    data: Arc::new(tokens.data.clone()),
                },
            );
            match edits {
                Some(edits) => {
                    to_value(SemanticTokensFullDeltaResult::TokensDelta(SemanticTokensDelta {
                        result_id: Some(id),
                        edits,
                    }))
                }
                None => to_value(SemanticTokensFullDeltaResult::Tokens(tokens)),
            }
        }
        "textDocument/diagnostic" => {
            let p: DocumentDiagnosticParams = parse(params)?;
            let uri = p.text_document.uri.clone();
            let Some(pulled) = pull_diagnostics(world, &uri) else {
                return Err((ErrorCode::InvalidParams as i32, format!("读不到文档：{uri}")));
            };
            // 客户端回传的 previousResultId 与当前一致 ⇒ 内容没变，回 Unchanged（协议允许整篇也行，
            // 但 Unchanged 能让 VS Code 跳过整份 items 的解析）。
            let unchanged = p
                .previous_result_id
                .as_ref()
                .is_some_and(|prev| *prev == pulled.result_id);
            if unchanged {
                return to_value(DocumentDiagnosticReportKind::Unchanged(
                    lsp_types::UnchangedDocumentDiagnosticReport {
                        result_id: pulled.result_id,
                    },
                ));
            }
            to_value(DocumentDiagnosticReportKind::Full(FullDocumentDiagnosticReport {
                result_id: Some(pulled.result_id),
                items: pulled.items,
            }))
        }
        "workspace/diagnostic" => {
            let p: WorkspaceDiagnosticParams = parse(params)?;
            // 归一键 → (客户端拼写, previousResultId)。清空旧报告时必须回客户端原拼写。
            let prev: FxHashMap<Url, (Url, String)> = p
                .previous_result_ids
                .iter()
                .map(|r: &PreviousResultId| {
                    (
                        crate::lang::index::canon(&r.uri),
                        (r.uri.clone(), r.value.clone()),
                    )
                })
                .collect();

            // 候选面 = 打开中的文档（缓冲区为准）+ 索引里有诊断的已关闭文件（读盘重算）。
            // 后者在干净语料上是空集，所以常规请求不读盘；上限 500 防止病态项目把一次请求拖死。
            let mut targets: Vec<Url> = world.docs.iter().map(|d| d.uri.clone()).collect();
            let mut target_keys: FxHashSet<Url> =
                targets.iter().map(crate::lang::index::canon).collect();
            {
                let index = world.index.read().unwrap();
                for uri in index.files_with_diagnostics() {
                    if targets.len() >= 500 {
                        break;
                    }
                    let key = crate::lang::index::canon(&uri);
                    if target_keys.insert(key) {
                        // 回包用客户端最近一次拼写，而不是索引内部归一键。
                        targets.push(index.display(&uri));
                    }
                }
            }

            let mut reports: Vec<WorkspaceDocumentDiagnosticReport> = Vec::with_capacity(targets.len());
            for uri in targets {
                let key = crate::lang::index::canon(&uri);
                let Some(pulled) = pull_diagnostics(world, &uri) else { continue };
                let unchanged = prev
                    .get(&key)
                    .is_some_and(|(_, id)| *id == pulled.result_id);
                let version = pulled.version.map(|v| v as i64);
                reports.push(if unchanged {
                    WorkspaceDocumentDiagnosticReport::Unchanged(
                        WorkspaceUnchangedDocumentDiagnosticReport {
                            uri,
                            version,
                            unchanged_document_diagnostic_report:
                                lsp_types::UnchangedDocumentDiagnosticReport {
                                    result_id: pulled.result_id,
                                },
                        },
                    )
                } else {
                    WorkspaceDocumentDiagnosticReport::Full(WorkspaceFullDocumentDiagnosticReport {
                        uri,
                        version,
                        full_document_diagnostic_report: FullDocumentDiagnosticReport {
                            result_id: Some(pulled.result_id),
                            items: pulled.items,
                        },
                    })
                });
            }

            // 客户端还记着、但本次已不再有诊断的文件（修好 / 删除 / 移出项目）必须**明确清空**。
            // 只省略报告不会让客户端清掉 Problems：客户端会一直保留上一次的 full 报告。
            // 空 full 报告带 `resultId: null`：清空后客户端不再把它放进 previousResultIds。
            // 索引重建期间或 500 上限截断时保留旧报告，避免把尚未算完/没轮到的诊断误清空。
            if !world.index_inflight {
                let index = world.index.read().unwrap();
                for (key, (client_uri, _)) in &prev {
                    if target_keys.contains(key) {
                        continue;
                    }
                    // 索引里仍有诊断：多半是 500 上限外的文件，没轮到而已，不能清。
                    if index.file(key).map(|f| f.diag_count > 0).unwrap_or(false) {
                        continue;
                    }
                    reports.push(WorkspaceDocumentDiagnosticReport::Full(
                        WorkspaceFullDocumentDiagnosticReport {
                            uri: client_uri.clone(),
                            version: None,
                            full_document_diagnostic_report: FullDocumentDiagnosticReport {
                                result_id: None,
                                items: Vec::new(),
                            },
                        },
                    ));
                }
            }

            // 分包流式：客户端给了 partialResultToken 就先推块，最终响应留最后一块（协议允许两者并用）。
            if let Some(token) = p.partial_result_params.partial_result_token.clone() {
                const CHUNK: usize = 200;
                let total = reports.len();
                if total > CHUNK {
                    for chunk in reports[..total - CHUNK].chunks(CHUNK) {
                        let items = serde_json::to_value(chunk).unwrap_or(serde_json::Value::Null);
                        let params = serde_json::json!({ "token": token, "value": { "items": items } });
                        let _ = world.sender.send(Message::Notification(Notification {
                            method: "$/progress".to_string(),
                            params,
                        }));
                    }
                    reports = reports.split_off(total - CHUNK);
                }
            }
            to_value(WorkspaceDiagnosticReport { items: reports })
        }
        "textDocument/semanticTokens/range" => {
            let p: SemanticTokensRangeParams = parse(params)?;
            with_ctx(world, &p.text_document.uri, |ctx| {
                SemanticTokensResult::Tokens(semantic::range(ctx, p.range))
            })
        }
        "textDocument/codeLens" => {
            let p: CodeLensParams = parse(params)?;
            if !world.code_lens {
                return to_value(Vec::<CodeLens>::new());
            }
            with_ctx(world, &p.text_document.uri, |ctx| nav::code_lenses(ctx))
        }
        "textDocument/prepareCallHierarchy" => {
            let p: CallHierarchyPrepareParams = parse(params)?;
            with_ctx(world, &p.text_document_position_params.text_document.uri, |ctx| {
                nav::prepare_call_hierarchy(ctx, p.text_document_position_params.position)
            })
        }
        "callHierarchy/incomingCalls" => {
            let p: CallHierarchyIncomingCallsParams = parse(params)?;
            let uri = p.item.uri.clone();
            with_ctx(world, &uri, |ctx| nav::incoming_calls(ctx, &p.item))
        }
        "callHierarchy/outgoingCalls" => {
            let p: CallHierarchyOutgoingCallsParams = parse(params)?;
            let uri = p.item.uri.clone();
            with_ctx(world, &uri, |ctx| nav::outgoing_calls(ctx, &p.item))
        }
        "textDocument/foldingRange" => {
            let p: FoldingRangeParams = parse(params)?;
            with_ctx(world, &p.text_document.uri, |ctx| nav::folding_ranges(ctx))
        }
        "textDocument/selectionRange" => {
            let p: SelectionRangeParams = parse(params)?;
            with_ctx(world, &p.text_document.uri, |ctx| {
                p.positions
                    .iter()
                    .filter_map(|pos| nav::selection_range(ctx, *pos))
                    .collect::<Vec<SelectionRange>>()
            })
        }
        "textDocument/codeAction" => {
            let uri = params
                .get("textDocument")
                .and_then(|t| t.get("uri"))
                .and_then(|u| u.as_str())
                .and_then(|s| Url::parse(s).ok())
                .ok_or_else(|| (ErrorCode::InvalidParams as i32, "codeAction 缺 textDocument".into()))?;
            let range: lsp_types::Range = serde_json::from_value(
                params
                    .get("range")
                    .cloned()
                    .ok_or_else(|| (ErrorCode::InvalidParams as i32, "codeAction 缺 range".into()))?,
            )
            .map_err(|e| (ErrorCode::InvalidParams as i32, e.to_string()))?;
            let diags: Vec<lsp_types::Diagnostic> = params
                .get("context")
                .and_then(|c| c.get("diagnostics"))
                .and_then(|d| serde_json::from_value(d.clone()).ok())
                .unwrap_or_default();
            with_ctx(world, &uri, |ctx| actions::code_actions(ctx, range, &diags))
        }
        // 未实现的方法一律回 `null`，不回 `MethodNotFound`。
        //
        // 理由（兼容性）：客户端会主动发一批可选请求（`textDocument/inlayHint`、
        // `prepareCallHierarchy`、`workspace/workspaceFolders`、`codeLens` 等）。回错误会让
        // 一部分客户端在输出面板里刷红/弹提示，而 `null` 是协议允许的「本服务不提供」表达。
        _ => Ok(serde_json::Value::Null),
    }
}

/// 取「文档 + 分析 + 索引」快照后运行能力实现。
///
/// 为什么要有这层壳：`RwLock::read()` 的 guard 是临时值，`Ctx` 借它 —— 直接把
/// `&world.index.read().unwrap()` 塞进 `Ctx::new` 会得到一片 E0716。这里把 guard 绑定到
/// 局部变量，生命周期问题只在这一处解决。
fn with_ctx<R: serde::Serialize>(
    world: &mut World,
    uri: &Url,
    f: impl FnOnce(&Ctx) -> R,
) -> RpcResult {
    let (doc, analysis) = snapshot(world, uri)?;
    let index = world.index.read().unwrap();
    let ctx = Ctx::new(&world.host, &index, &doc, &analysis);
    to_value(f(&ctx))
}
fn parse<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Result<T, (i32, String)> {
    serde_json::from_value(v).map_err(|e| (ErrorCode::InvalidParams as i32, e.to_string()))
}

fn to_value<T: serde::Serialize>(v: T) -> RpcResult {
    serde_json::to_value(v).map_err(|e| (ErrorCode::InternalError as i32, e.to_string()))
}

/// 取「文档 + 分析」快照：文档必须已打开，分析走缓存。
fn snapshot(world: &mut World, uri: &Url) -> Result<(Document, Arc<FileAnalysis>), (i32, String)> {
    let doc = world
        .docs
        .get(uri)
        .cloned()
        .ok_or_else(|| (ErrorCode::InvalidParams as i32, format!("文档未打开：{uri}")))?;
    let analysis = {
        let index = world.index.read().unwrap();
        world.cache.get_or_analyze(&world.host, &index, &doc)
    };
    Ok((doc, analysis))
}

/// 通知也走 catch_unwind。
///
/// 为什么必须：请求路径有兜底、通知路径没有 —— 而通知才是热路径（每次按键一条 didChange）。
/// 一旦 didChange 里 panic，整个服务进程直接退出，编辑器只剩「语言服务已崩溃」。
fn handle_notification(world: &mut World, note: Notification) {
    let method = note.method.clone();
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| dispatch_notification(world, note)));
    if res.is_err() {
        log_message(
            &world.sender,
            lsp_types::MessageType::ERROR,
            &format!("{method} panic（本条通知已丢弃，服务继续运行）"),
        );
    }
}

fn dispatch_notification(world: &mut World, note: Notification) {
    match note.method.as_str() {
        "textDocument/didOpen" => {
            if let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(note.params) {
                let doc = Document::new(
                    p.text_document.uri.clone(),
                    p.text_document.version,
                    p.text_document.language_id,
                    p.text_document.text,
                );
                world.cache.invalidate(&doc.uri);
                // 重新打开的文件可能复用了版本号：旧语义 token 必须按归一键清掉。
                world.tokens.remove(&crate::lang::index::canon(&doc.uri));
                world.docs.open(doc.clone());
                // 索引以**缓冲区**为准：打开即并入，别的文件查引用/改名不会看到磁盘旧位置。
                refresh_index_for(world, &doc);
                world.dirty.insert(doc.uri);
                world.diag_due = Some(Instant::now());
            }
        }
        "textDocument/didChange" => {
            if let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(note.params) {
                let uri = p.text_document.uri.clone();
                if let Some(doc) = world.docs.get_mut(&uri) {
                    let stats = doc.apply(p.text_document.version, &p.content_changes);
                    if stats.dropped > 0 || stats.version_backwards {
                        log_message(
                            &world.sender,
                            lsp_types::MessageType::WARNING,
                            &format!(
                                "didChange 与文档状态不同步：丢弃 {} 条越界变更{}",
                                stats.dropped,
                                if stats.version_backwards { "，版本号未前进" } else { "" }
                            ),
                        );
                    }
                    world.cache.invalidate(&uri);
                    world.dirty.insert(uri);
                    world.diag_due = Some(Instant::now() + world.debounce);
                }
            }
        }
        "textDocument/didSave" => {
            if let Ok(p) = serde_json::from_value::<DidSaveTextDocumentParams>(note.params) {
                let uri = p.text_document.uri;
                // 保存后索引里的调用点会变：把这个文件重新并入索引（不重建全项目）。
                if let Some(doc) = world.docs.get(&uri).cloned() {
                    refresh_index_for(world, &doc);
                }
            }
        }
        "textDocument/didClose" => {
            if let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(note.params) {
                let uri = p.text_document.uri;
                world.docs.close(&uri);
                world.cache.invalidate(&uri);
                world.tokens.remove(&crate::lang::index::canon(&uri));
                world.dirty.remove(&uri);
                // 关闭后这个文件不再由缓冲区代表：索引必须切回磁盘上的内容，
                // 否则未保存的 #FUNCTION/变量声明会继续影响其它文件。
                restore_index_from_disk(world, &uri);
                publish_diagnostics(world, uri, Vec::new());
            }
        }
        "workspace/didChangeWatchedFiles" => {
            // 分两类处理：
            // - 改了「项目上下文」（CSV / *.erh / *.erd / emuera.config）⇒ 重载 host + 全量重建；
            //   `.erd` 是用户变量关键字表（补全/悬停的数据源），当普通 ERB 重扫会污染符号索引且
            //   关键字表不刷新，所以必须走上下文重载。
            // - 改了普通 ERB ⇒ 只重扫那几个文件（旧实现一律全量重建：4,517 文件 3.28 s）。
            let Some(root) = world.root.clone() else { return };
            let params: Option<lsp_types::DidChangeWatchedFilesParams> =
                serde_json::from_value(note.params.clone()).ok();
            let mut need_full = false;
            let mut single: Vec<(Url, u32)> = Vec::new();
            for c in params.iter().flat_map(|p| p.changes.iter()) {
                let ctx_file = c
                    .uri
                    .to_file_path()
                    .ok()
                    .map(|p| {
                        let n = p
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        n.ends_with(".erh")
                            || n.ends_with(".csv")
                            || n.ends_with(".erd")
                            || n == "emuera.config"
                    })
                    .unwrap_or(false);
                if ctx_file {
                    need_full = true;
                    break;
                }
                let typ = if c.typ == lsp_types::FileChangeType::DELETED { 3 } else { 2 };
                single.push((c.uri.clone(), typ));
            }
            if need_full {
                log_message(&world.sender, lsp_types::MessageType::INFO, "项目上下文变更：重载配置并重建索引");
                reload_context(world, root);
            } else {
                for (uri, typ) in single {
                    apply_watched_file(world, &uri, typ);
                }
            }
        }
        "workspace/didChangeWatchedFiles_changed" => {}
        "workspace/didChangeWorkspaceFolders" => {
            if let Some(root) = world.root.clone() {
                rebuild_index(world, root);
            }
        }
        "workspace/didChangeConfiguration" => {
            if let Ok(v) = serde_json::from_value::<serde_json::Value>(note.params) {
                if let Some(ms) = v
                    .pointer("/settings/emueraLsp/debounceMs")
                    .and_then(|x| x.as_u64())
                {
                    world.debounce = Duration::from_millis(ms.clamp(10, 2000));
                }
            }
        }
        "$/cancelRequest" => {}
        _ => {}
    }
}

/// 用缓冲区内容刷新该文件在索引里的投影。
///
/// 这是「索引位置」与「缓冲区文本」不脱钩的唯一办法：打开、保存、以及每次去抖诊断都会走这里。
fn refresh_index_for(world: &mut World, doc: &Document) {
    let analysis = {
        let index = world.index.read().unwrap();
        world.cache.get_or_analyze(&world.host, &index, doc)
    };
    world.index.write().unwrap().upsert(doc.uri.clone(), &analysis);
}

/// 关闭文档后把索引投影切回磁盘内容（不存在则移除；暂时读失败保留最近一次投影）。
fn restore_index_from_disk(world: &mut World, uri: &Url) {
    let key = crate::lang::index::canon(uri);
    let Ok(path) = uri.to_file_path() else {
        // untitled / 非 file URI 没有磁盘来源，关闭后不能继续留在索引里。
        world.index.write().unwrap().remove(&key);
        return;
    };
    match std::fs::read(&path) {
        Ok(bytes) => {
            let text = erbcc_lang::logical::decode_bytes(&bytes);
            // 保留客户端拼写：索引内部还用 canon 归一，但回包继续用客户端 URI。
            let doc = Document::new(uri.clone(), 0, "erb".into(), text);
            world.cache.invalidate(&key);
            refresh_index_for(world, &doc);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            world.index.write().unwrap().remove(&key);
        }
        Err(_) => {}
    }
}

/// 单个被监视文件的变化：已删除 ⇒ 从索引摘掉；否则重读磁盘并只更新这一个文件。
///
/// 打开中的文档以缓冲区为准（磁盘变化不覆盖用户的未保存内容）。
fn apply_watched_file(world: &mut World, uri: &Url, typ: u32) {
    let key = crate::lang::index::canon(uri);
    if typ == 3 {
        world.index.write().unwrap().remove(&key);
        return;
    }
    if world.docs.get(uri).is_some() {
        return;
    }
    let Ok(path) = uri.to_file_path() else { return };
    let Ok(bytes) = std::fs::read(&path) else { return };
    let text = erbcc_lang::logical::decode_bytes(&bytes);
    let doc = Document::new(uri.clone(), 0, "erb".into(), text);
    refresh_index_for(world, &doc);
}

/// 项目上下文（CSV / *.erh / emuera.config）变了：**重载 LangHost** 再全量重建。
///
/// 旧实现只重建索引、复用旧 host —— 改名表、宏表、词法开关改了等于没改，且代际不变使所有缓存继续命中。
fn reload_context(world: &mut World, root: PathBuf) {
    let generation = world.host.generation.wrapping_add(1);
    world.host = Arc::new(LangHost::with_project_at(&root, generation));
    world.cache.clear();
    world.tokens.clear();
    let open: Vec<Url> = world.docs.iter().map(|d| d.uri.clone()).collect();
    for uri in open {
        world.dirty.insert(uri);
    }
    world.diag_due = Some(Instant::now());
    log_message(
        &world.sender,
        lsp_types::MessageType::INFO,
        &format!("项目上下文已重载（第 {generation} 代）"),
    );
    rebuild_index(world, root);
}

fn rebuild_index(world: &mut World, root: PathBuf) {
    if world.index_inflight {
        // 旧实现直接 return：重建期间到达的变更被永久丢弃（那次保存再也不进索引）。
        world.reindex_pending = true;
        return;
    }
    world.index_inflight = true;
    let host = world.host.clone();
    let tx = world.event_tx.clone();
    std::thread::Builder::new()
        .name("reindex".into())
        .spawn(move || {
            let idx = SymbolIndex::build(&host, &root, &|_, _| {});
            let _ = tx.send(Event::Index(Box::new(idx)));
        })
        .ok();
}

/// 把脏文档的诊断跑一遍（去抖到期时调用）。
fn flush_diagnostics(world: &mut World) {
    trace_msg(&format!("flush 进入 · dirty={}", world.dirty.len()));
    world.diag_due = None;
    if world.dirty.is_empty() {
        return;
    }
    let uris: Vec<Url> = world.dirty.drain().collect();
    trace_msg(&format!("flush 开始 {} 条", uris.len()));
    for uri in uris {
        // 版本守卫：分析取的是「当前版本」，期间若又变，下一次 didChange 会再排一次。
        let Some(doc) = world.docs.get(&uri).cloned() else { continue };
        let analysis = {
            let index = world.index.read().unwrap();
            world.cache.get_or_analyze(&world.host, &index, &doc)
        };
        // 回灌索引：让「引用/改名/跳转」看到的是缓冲区里的最新位置，
        // 而不是上一次保存时的旧行号（旧实现跨文件编辑会因此错位）。
        world.index.write().unwrap().upsert(uri.clone(), &analysis);
        trace_msg(&format!("flush 回灌索引 {uri}"));
        let diags = diagnostics_of(&doc, &analysis);
        trace_msg(&format!("flush 发布 {uri} · {} 条", diags.len()));
        publish_diagnostics(world, uri, diags);
    }
}

/// `FileAnalysis` → LSP 诊断（位置已在分析层换算成 UTF-16）。
/// 一份文档的诊断快照：`(result_id, 版本, 诊断项)`。
///
/// `textDocument/diagnostic` 与 `workspace/diagnostic` **共用**这一个入口 —— 两处各算一套的话，
/// 「工作区诊断」和「单文档诊断」迟早给出不同结果。`result_id` 由
/// `版本:语义代际:内容指纹` 构成，客户端把它回传，内容没变就只回 `Unchanged`
/// （省掉整份 items 的序列化）。
struct Pulled {
    /// 打开文档的同步版本；已关闭文件没有 LSP 版本，协议允许且应为 `None`。
    version: Option<i32>,
    result_id: String,
    items: Vec<lsp_types::Diagnostic>,
}

fn diagnostic_result_id(doc: &Document, epoch: u64) -> String {
    // 版本号不是内容判据：关闭文件版本恒为 0，重开也可能复用版本号。结果 ID 必须带内容指纹，
    // 否则磁盘/缓冲区内容已变、但 version × epoch 没变时，客户端会收到 `unchanged` 而保留旧诊断。
    format!("{}:{}:{:x}", doc.version, epoch, doc.fingerprint)
}

fn pull_diagnostics(world: &mut World, uri: &Url) -> Option<Pulled> {
    // 打开中的文档以**缓冲区**为准；已关闭的文件以磁盘为准。
    let open = world.docs.get(uri).cloned();
    let version = open.as_ref().map(|d| d.version);
    let doc = match open {
        Some(d) => d,
        None => {
            let path = uri.to_file_path().ok()?;
            let bytes = std::fs::read(&path).ok()?;
            let text = erbcc_lang::logical::decode_bytes(&bytes);
            Document::new(uri.clone(), 0, "erb".into(), text)
        }
    };
    let (analysis, epoch) = {
        let index = world.index.read().unwrap();
        (
            world.cache.get_or_analyze(&world.host, &index, &doc),
            semantic_epoch(index.epoch(), world.host.generation),
        )
    };
    Some(Pulled {
        version,
        result_id: diagnostic_result_id(&doc, epoch),
        items: diagnostics_of(&doc, &analysis),
    })
}

fn diagnostics_of(doc: &Document, analysis: &FileAnalysis) -> Vec<lsp_types::Diagnostic> {
    let mut out = Vec::with_capacity(analysis.diags.len());
    let line_count = doc.line_count();
    for d in &analysis.diags {
        if d.line >= line_count {
            continue;
        }
        let line_text = doc.line(d.line).unwrap_or("");
        let max_col = crate::text::utf16_len(line_text);
        let col = d.col.min(max_col);
        let end = d.end_col.min(max_col).max(col + 1).min(max_col.max(col + 1));
        out.push(lsp_types::Diagnostic {
            range: lsp_types::Range {
                start: Position { line: d.line, character: col },
                end: Position { line: d.line, character: end },
            },
            severity: Some(match d.severity {
                crate::lang::lex::Sev::Error => lsp_types::DiagnosticSeverity::ERROR,
                crate::lang::lex::Sev::Warning => lsp_types::DiagnosticSeverity::WARNING,
                crate::lang::lex::Sev::Info => lsp_types::DiagnosticSeverity::INFORMATION,
            }),
            code: Some(lsp_types::NumberOrString::String(d.code.to_string())),
            code_description: None,
            source: Some(SERVER_NAME.to_string()),
            message: d.message.clone(),
            related_information: None,
            tags: None,
            data: None,
        });
    }
    out
}

fn publish_diagnostics(world: &World, uri: Url, diagnostics: Vec<lsp_types::Diagnostic>) {
    let params = PublishDiagnosticsParams { uri, diagnostics, version: None };
    let note = Notification::new("textDocument/publishDiagnostics".into(), params);
    let _ = world.sender.send(Message::Notification(note));
}

/// 消息级 trace（`EMUERA_LSP_LOG` 门控）：只在排障时开，正常路径零成本（一次 env 查询由
/// `OnceLock` 缓存）。
///
/// 为什么需要它：线协议测试里「服务端静默」时，只有 stderr（通常为空）和消息序列能定位问题。
fn trace_msg(msg: &str) {
    use std::io::Write;
    static ON: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let path = ON.get_or_init(|| std::env::var("EMUERA_LSP_LOG").ok().map(std::path::PathBuf::from));
    let Some(path) = path else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

fn log_message(sender: &Sender<Message>, typ: lsp_types::MessageType, message: &str) {
    let params = lsp_types::LogMessageParams { typ, message: message.to_string() };
    let note = Notification::new("window/logMessage".into(), params);
    let _ = sender.send(Message::Notification(note));
}

fn respond(world: &World, id: RequestId, value: serde_json::Value) {
    let _ = world.sender.send(Message::Response(Response::new_ok(id, value)));
}

fn respond_err(world: &World, id: RequestId, code: i32, message: String) {
    let _ = world.sender.send(Message::Response(Response::new_err(id, code, message)));
}

/// 未使用的占位：保留 `Path` 导入给未来 `file_operations` 用。
fn _unused(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Url;

    #[test]
    fn diagnostics_clamp_to_line_width() {
        let doc = Document::new(
            Url::parse("file:///t.erb").unwrap(),
            1,
            "erb".into(),
            "PRINT 1\n".to_string(),
        );
        let mut a = FileAnalysis::default();
        a.diags.push(crate::lang::lex::Diagnostic {
            line: 0,
            col: 999,
            end_col: 1000,
            severity: crate::lang::lex::Sev::Error,
            code: "erb-syntax",
            message: "x".into(),
        });
        let out = diagnostics_of(&doc, &a);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].range.start.character, 7);
    }
}
