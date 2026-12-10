//! emuera-lsp 入口：stdio 上的 LSP 服务器。
//!
//! ```text
//! cargo run --release          # 构建后由编辑器通过 stdio 拉起
//! ```

use tower_lsp::{LspService, Server};

use emuera_lsp::backend::Backend;

#[tokio::main]
async fn main() {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    let (service, socket) = LspService::build(Backend::new).finish();
    Server::new(stdin, stdout, socket).serve(service).await;
}
