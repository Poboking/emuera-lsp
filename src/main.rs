//! 进程入口。
//!
//! stdio 是协议通道：**任何时候都不许往 stdout 打日志**（一句 `println!` 就能让编辑器断连）。
//! 日志一律走 stderr 或 `window/logMessage`。

fn main() {
    // 崩溃也要留下线索：panic 默认输出到 stderr，这里补一行来源标识。
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        eprintln!("[emuera-lsp] panic: {info}");
        default_hook(info);
    }));

    if let Err(e) = emuera_lsp::server::run() {
        eprintln!("[emuera-lsp] 启动失败: {e}");
        std::process::exit(1);
    }
}
