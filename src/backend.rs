//! LSP 协议翻译层：只做「纯判据 → LSP 类型」与「文档表维护」，不含任何语义判据。
//!
//! 所有语义来自 `analysis`。这一层薄是刻意的：换编辑器 / 换 LSP 版本只动这里，
//! 判据不动；反过来加语言能力（诊断/补全/悬停）只动 analysis，协议不动。

use std::collections::HashMap;
use std::sync::Mutex;

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer};

use crate::analysis::{self, CompletionKind, Severity};

/// 文档表：URI → 当前正文。诊断与补全都从这里取，不信任客户端的增量内容。
/// 原型用全量同步（TextDocumentSyncKind::FULL），没有增量 patch 的状态机负担。
#[derive(Default)]
pub struct Backend {
    pub client: Option<Client>,
    docs: Mutex<HashMap<Url, String>>,
}

impl Backend {
    pub fn new(client: Client) -> Self {
        Self { client: Some(client), docs: Mutex::new(HashMap::new()) }
    }

    fn text_of(&self, uri: &Url) -> Option<String> {
        self.docs.lock().ok()?.get(uri).cloned()
    }

    /// 发布诊断：analysis::diagnose → lsp Diagnostic[]。
    async fn publish(&self, uri: Url, text: &str) {
        let ds: Vec<Diagnostic> = analysis::diagnose(text)
            .into_iter()
            .map(|d| Diagnostic {
                range: Range {
                    start: Position { line: d.line, character: d.character },
                    // 词法错误没有精确跨度：给一个字符宽的下划线，至少能定位到列。
                    end: Position { line: d.line, character: d.character.saturating_add(1) },
                },
                severity: Some(match d.severity {
                    Severity::Error => DiagnosticSeverity::ERROR,
                    Severity::Warning => DiagnosticSeverity::WARNING,
                }),
                source: Some("emuera-lsp".into()),
                message: d.message,
                ..Default::default()
            })
            .collect();
        if let Some(c) = &self.client {
            c.publish_diagnostics(uri, ds, None).await;
        }
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(&self, _: InitializeParams) -> Result<InitializeResult> {
        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec!["@".into(), "#".into()]),
                    resolve_provider: Some(false),
                    ..Default::default()
                }),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                definition_provider: Some(OneOf::Left(true)),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "emuera-lsp".into(),
                version: Some(env!("CARGO_PKG_VERSION").into()),
            }),
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        if let Some(c) = &self.client {
            c.log_message(MessageType::INFO, "emuera-lsp ready (vendored erbcc-lang backed)").await;
        }
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    async fn did_open(&self, p: DidOpenTextDocumentParams) {
        let uri = p.text_document.uri;
        let text = p.text_document.text;
        self.publish(uri.clone(), &text).await;
        if let Ok(mut d) = self.docs.lock() {
            d.insert(uri, text);
        }
    }

    async fn did_change(&self, p: DidChangeTextDocumentParams) {
        let uri = p.text_document.uri;
        // FULL 同步：最后一个 change 的 text 就是全文。
        let Some(text) = p.content_changes.into_iter().last().map(|c| c.text) else {
            return;
        };
        self.publish(uri.clone(), &text).await;
        if let Ok(mut d) = self.docs.lock() {
            d.insert(uri, text);
        }
    }

    async fn did_close(&self, p: DidCloseTextDocumentParams) {
        if let Ok(mut d) = self.docs.lock() {
            d.remove(&p.text_document.uri);
        }
        // 清空诊断，避免关了文件还留波浪线。
        if let Some(c) = &self.client {
            c.publish_diagnostics(p.text_document.uri, vec![], None).await;
        }
    }

    async fn completion(&self, p: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = &p.text_document_position.text_document.uri;
        let pos = p.text_document_position.position;
        let Some(text) = self.text_of(uri) else {
            return Ok(Some(CompletionResponse::Array(vec![])));
        };
        let items = analysis::complete(&text, pos.line, pos.character)
            .into_iter()
            .map(|c| CompletionItem {
                label: c.label,
                kind: Some(match c.kind {
                    CompletionKind::Function => CompletionItemKind::FUNCTION,
                    CompletionKind::Statement => CompletionItemKind::KEYWORD,
                    CompletionKind::Keyword => CompletionItemKind::VARIABLE,
                }),
                detail: Some(c.detail),
                ..Default::default()
            })
            .collect();
        Ok(Some(CompletionResponse::Array(items)))
    }

    async fn hover(&self, p: HoverParams) -> Result<Option<Hover>> {
        let uri = &p.text_document_position_params.text_document.uri;
        let pos = p.text_document_position_params.position;
        let Some(text) = self.text_of(uri) else {
            return Ok(None);
        };
        Ok(analysis::hover(&text, pos.line, pos.character).map(|h| Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: h.detail,
            }),
            range: None,
        }))
    }

    async fn goto_definition(&self, p: GotoDefinitionParams) -> Result<Option<GotoDefinitionResponse>> {
        let uri = &p.text_document_position_params.text_document.uri;
        let pos = p.text_document_position_params.position;
        let Some(text) = self.text_of(uri) else {
            return Ok(None);
        };
        Ok(analysis::definition(&text, pos.line, pos.character).map(|loc| {
            GotoDefinitionResponse::Scalar(Location {
                uri: uri.clone(),
                range: Range {
                    start: Position { line: loc.line, character: loc.character },
                    end: Position {
                        line: loc.line,
                        character: loc.character.saturating_add(loc.length),
                    },
                },
            })
        }))
    }
}
