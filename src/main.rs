//! 进程入口。
//!
//! stdio 是协议通道：**任何时候都不许往 stdout 打日志**（一句 `println!` 就能让编辑器断连）。
//! 日志一律走 stderr 或 `window/logMessage`。
//!
//! 唯一的 stdout 用途是命令行自检（`--version` / `--help` / `--doctor`）：它们**不启动协议循环**，
//! 打完就退出。早前这些参数会被当成「无参数」直接进 LSP 主循环，于是 `emuera-lsp --version`
//! 在终端里表现成「挂住不动」—— 而排障说明第一句恰恰就是让用户跑它。

/// 启动期文件日志：设了 `EMUERA_LSP_LOG=<路径>` 就逐行追加。
///
/// 为什么需要：语言服务是被编辑器拉起的，stderr 往往没人接；「起没起来、读到什么参数、
/// 为什么退出」只能靠文件留痕。VS Code 扩展会把这条日志指到系统临时目录（见 extension.ts）。
fn log_start(msg: &str) {
    use std::io::Write;
    let Ok(path) = std::env::var("EMUERA_LSP_LOG") else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{}] {msg}", env!("CARGO_PKG_VERSION"));
    }
}

fn main() {
    // 崩溃也要留下线索：panic 默认输出到 stderr，这里补一行来源标识。
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        eprintln!("[emuera-lsp] panic: {info}");
        default_hook(info);
    }));

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        match first.as_str() {
            "-V" | "--version" | "version" => {
                println!("emuera-lsp {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "-h" | "--help" | "help" => {
                print_help();
                return;
            }
            "--doctor" => {
                print_doctor(args.get(1).map(String::as_str));
                return;
            }
            // 未知参数：明确报错退出，而不是静默进协议循环（否则用户以为它卡死）。
            other => {
                eprintln!("[emuera-lsp] 未知参数 `{other}`");
                eprintln!("试试 `emuera-lsp --help`（这个二进制是 LSP 服务端，由编辑器拉起）");
                std::process::exit(2);
            }
        }
    }

    log_start(&format!("start pid={} args={:?}", std::process::id(), args));
    if let Err(e) = emuera_lsp::server::run() {
        log_start(&format!("exit with error: {e}"));
        eprintln!("[emuera-lsp] 启动失败: {e}");
        std::process::exit(1);
    }
    log_start("exit ok");
}

fn print_help() {
    println!(
        "emuera-lsp {} —— Emuera ERB 语言服务器（LSP over stdio）

用法：
  emuera-lsp                由编辑器拉起，走 stdio；不要手动运行
  emuera-lsp --version      打印版本
  emuera-lsp --help         打印本帮助
  emuera-lsp --doctor [根]  自检：打印项目上下文（配置/宏表/改名表/关键字表/文件数）
                            不给根目录时按当前目录向上找 `ERB/` 或 `CSV/` + `emuera.config`

接入：
  VS Code  见 vscode-extension/（`emueraLsp.serverPath` 指向本二进制）
  Neovim   `vim.lsp.config('emuera_lsp', {{ cmd = {{ 'emuera-lsp' }}, filetypes = {{ 'erb' }} }})`
  Zed      见 zed-extension/（`zed: install dev extension`）",
        env!("CARGO_PKG_VERSION")
    );
}

fn print_doctor(root: Option<&str>) {
    use std::path::PathBuf;
    let start = root
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let Some(root) = emuera_lsp::lang::config::ProjectConfig::detect(&start) else {
        eprintln!(
            "[doctor] 从 {} 向上没找到项目根（需含 `ERB/`，或 `CSV/` + `emuera.config`）",
            start.display()
        );
        std::process::exit(1);
    };
    let t0 = std::time::Instant::now();
    let host = emuera_lsp::lang::LangHost::with_project(&root);
    let load_ms = t0.elapsed().as_millis();
    let files = emuera_lsp::lang::index::collect_sources(&root.join("ERB"));
    println!("项目根      {}", root.display());
    println!("源文件      {} 个 .erb/.erh", files.len());
    println!("装载耗时    {load_ms} ms（config + ERH 宏表 + 改名表 + CSV/ERD 关键字）");
    println!("词法配置    {}", host.lexer_note());
    println!("宏表        {} 条（ERH）", host.project.macros.len());
    println!("改名表      {} 条", host.project.rename_map.len());
    println!("关键字      {} 条（CSV + ERD）", host.keywords.len());
    // `note` 就是词法配置的说明串，已经打在上面那行里了；只在它真的带额外信息时才单列。
    if !host.project.note.is_empty() && !host.lexer_note().contains(&host.project.note) {
        println!("注意        {}", host.project.note);
    }
}
