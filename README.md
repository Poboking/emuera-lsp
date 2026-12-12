# emuera-lsp

**Emuera ERB 的语言服务器。** 诊断判据直接来自编译器（`erbcc-rs` 的语句解析器），
不是「看起来像不像 ERB」的启发式；能力面覆盖补全、悬停、跳转、引用、重命名、文档/工作区符号、
语义高亮、折叠、签名帮助、选择范围与快速修复。

```text
语言协议：LSP over stdio · 位置口径 UTF-16 · 同步方式 incremental
实现：Rust（单线程主循环 + 后台索引线程 + 并行符号扫描）
语义前端：crates/erbcc-lang（从 erbcc-rs 逐字节抽取的 9 个模块 + 4 份词表，带漂移闸）
clone 即可 cargo build —— 不需要同机 checkout 兄弟仓
```

---

## 1. 为什么重写：上一版的诊断有 90% 是误报

上一版（v0.1）的诊断是「逐物理行跑词法器」。它在真实语料上会把**每一条赋值语句**标红
（`予期しない代入演算子'='`），因为它给词法器传了 `flag::NONE`，而 `=` 是否合法由
`flag::ASSIGNMENT` 决定（`erbcc-rs/src/lexer.rs:1063`）。同族问题还有三处：漏了
`CSV/_Rename.csv` 改名表（语料 17,600 处 `[[角色名]]`）、漏了 ERH `#DEFINE` 宏表、以及
逐物理行切分绕过了编译器自己的 `{}` 连续块 / `[SKIPSTART]` 预处理状态机。

同一批文件（语料 `eraTW4.981-261116-EAGLOV3`，4,517 个 ERB/ERH 等距抽样 400 个）实测：

| 口径 | 报错条数 | 有报错的文件 |
|---|---|---|
| v0.1：物理行 + `flag::NONE` | 25,810 | 356 / 400 |
| v0.2：逻辑行 + `StmtParser` + 改名表 + 宏表 | **0** | **0 / 400** |

这就是本项目的立项理由：**编辑器里标红的东西必须是编译器真会拒的东西**。回归闸
`tests/corpus.rs` 把这条钉死（抽样 300 文件，任何一条诊断即判红）。

---

## 2. 能力面

| 能力 | 说明 | 实现落点 |
|---|---|---|
| 诊断 | 逻辑行读取器（`{}` 连续块、`[IF]/[SKIPSTART]` 预处理、BOM/CP932 回退）+ 编译器 `StmtParser` 语句解析 | `lang/lex.rs` |
| 补全 | 语句位/表达式位/`#` 指令位/`@` 函数位/`FAMILY:` 关键字位五档位置门；服务端按已输入前缀过滤 | `features/completion.rs` |
| 悬停 | 局部/全局 `#DIM` 变量 → 用户函数（含原型形参与定义位置）→ CSV 关键字 → 内建函数 → 指令 alias → 词法类别 | `features/hover.rs` |
| 定义跳转 | 跨文件（函数 + **文件级 `#DIM` 全局变量**）+ 本文件 `$` 标签与局部变量 | `features/nav.rs` |
| 引用 / 高亮 | 跨文件调用点（索引里的 `CallSite`） | `features/nav.rs` |
| 重命名 | 全局函数改定义 + 全部调用点；局部变量/`$` 标签仅本文件 | `features/nav.rs` |
| 文档符号 | `@` 函数为父，`#DIM`/`#DEFINE` 为子 | `features/nav.rs` |
| 工作区符号 | 全项目 13 万条定义按前缀/子串检索（上限 200） | `lang/index.rs` |
| 语义高亮 | 指令/内建/用户函数/变量族/CSV 关键字/局部与全局变量/宏/字符串/数字/注释，12 类 token | `features/semantic.rs` |
| 折叠 | 函数体、`[SKIPSTART]..[SKIPEND]`、连续注释块 | `features/nav.rs` |
| 签名帮助 | 用户原型形参名 + 内建函数元数；`activeParameter` 跟踪逗号 | `features/completion.rs` |
| 选择范围 | 词 → 行 → 所在函数 → 全文 | `features/nav.rs` |
| 快速修复 | 缺失函数/标签生成存根；拼错时按编辑距离改到相近定义 | `features/actions.rs` |

---

## 3. 架构

```text
Cargo.toml                 workspace（根包 = emuera-lsp）+ 成员 crates/erbcc-lang
crates/erbcc-lang/         语言前端（真 crate，可独立发布）
  src/{lexer,logical,stmt,config,keywords,tables,scan,types,java_unicode_upper}.rs
                            从上游 erbcc-rs 逐字节抽取（sync.py 生成，upstream.lock 记 sha）
  src/corpus_cache.rs      唯一的 IO shim（上游那份依赖整套构建编排 pipeline）
  src/embedded.rs          词表的编译期嵌入（第二个、也是最后一个非上游文件）
  tests/data/*.tsv         4 份词表（funcodes / builtins / opcodes / fold）
src/
  text.rs        UTF-16 ↔ 字节 ↔ 行索引（全仓唯一的位置换算入口）
  doc.rs         文档表：增量编辑、版本号
  analyze.rs     按文件的分析缓存（版本 + 项目代数双键）
  lang/
    tables.rs    词表门面（转发 erbcc-lang::embedded）
    config.rs    项目上下文：emuera.config 开关 / ERH 宏表 / _Rename.csv（含按名查表）
    keywords.rs  CSV 关键字的可枚举投影（单测与 KeywordTables::fold 逐条对拍）
    lex.rs       逻辑行 → 语句解析 → 诊断/符号/调用点（+ 轻量分词 + 作用域判定）
    index.rs     项目级符号索引（rayon 并行；函数与全局变量分表；用户方法表引用计数）
  features/      能力实现（纯函数：(Ctx, Position) → 协议类型）
  server.rs      lsp-server 主循环：去抖、后台索引、结构体快照
zed-extension/   Zed 扩展外壳（wasm cdylib，独立 workspace，不影响 cargo build）
```

三条纪律（写进代码注释，也写在这里）：

1. **位置一律 UTF-16 code unit**，换算只走 `text.rs`。上一版把字节长度当列宽，`@留琴动画样例`
   的跳转 range 会越过标签 3 倍长度。
2. **不手抄词表、不复刻判据**：诊断是编译器的结论；CSV 关键字表自带「与 `KeywordTables::fold`
   逐条对拍」的单测，漂了立刻红。
3. **一个语义只落一处**：能力层只消费 `FileAnalysis` 与 `SymbolIndex`，不自己再算一遍。

线程模型：

```text
主线程（lsp-server 主循环）── 收消息 / 派发能力 / 发布诊断
  ├─ lsp-reader 线程：把 stdin 解帧投进事件通道
  ├─ indexer 线程：rayon 并行扫全项目，建完把索引回灌主线程（期间编辑器照常可用）
  └─ 去抖：didChange 后 debounceMs（默认 120ms，可配）才跑诊断；版本号即取消令牌
```

---

## 4. 性能读数（本机实测）

**端到端（真项目根 + 真语料文件，`python tests/e2e_real.py …`，release 构建）**

```text
initialize: 186 ms · 能力 16 项 · 同步方式 2(incremental)
didOpen → 诊断: 3 ms · 1205 行 · 诊断 0 条
didChange → 诊断: 129 ms（含 120 ms 去抖）
索引就绪：5090 个文件 · 136102 条定义 · 125251 个用户函数
textDocument/completion: 8 ms · 7 项（前缀过滤后）
textDocument/hover: 0 ms
textDocument/semanticTokens/full: 2 ms · 10330 token
textDocument/documentSymbol: 1 ms · 16 项
workspace/symbol: 56 ms · 200 项（上限 200）
```

**分层（`cargo run --release --example bench -- <游戏根> 300`）**

| 项目 | 读数 |
|---|---|
| 项目上下文装载（config + 217 份 ERH 宏表 + 2,056 条改名表 + 3,891 条关键字） | 174 ms（一次性） |
| 单文件分析（含诊断 + 符号 + 调用点） | 472 行文件 **0.3 ms**；52,709 行 / 2.3 MB 文件 **40.8 ms** |
| 其中分相（52k 行文件） | 逻辑行读取 7.5 ms · 语句解析 13.0 ms · 分词 9.6 ms · 改名 2.0 ms |
| 语义高亮整篇编码（52k 行 → 44,673 token） | 28.6 ms（按需触发，不进编辑热路径） |
| 补全一次（行首，前缀过滤后） | 0.13 ms |
| 悬停一次 | 1–2 µs |
| 全项目索引（5,090 文件 / 193 MB / 13.6 万条定义） | **5.5 s**（后台线程，启动时一次） |

> 冷盘读 193 MB 本身要 244 ms（并行），索引的 5.5 s 里绝大部分是逐文件 open+decode+分析；
> 编辑器里打开的文档来自客户端推送的文本，**不读盘**，所以按键热路径只吃上面「单文件分析」那一行。

---

## 5. 词表与前端同步（`crates/erbcc-lang`）

语言前端不是「裸 vendoring」，而是一份**可机检的抽取副本**：

```bash
python crates/erbcc-lang/sync.py --upstream <...>/tools/erbcc-rs          # 重新抽取 + 写 upstream.lock
python crates/erbcc-lang/sync.py --upstream <...>/tools/erbcc-rs --check  # 只报漂移（exit 1）
```

- `upstream.lock` 记录上游 git rev 与**逐文件 sha256**（9 个 .rs + 4 份 TSV）。
- `sync.py` 带**闭包自检**：扫 `crate::X` 引用，上游若新增闭包外耦合（例如 `stmt` 开始引用 `ir`），
  脚本当场报错退出 —— 不会静默少拷文件。这是它与「把文件拷进来就不管了」的本质区别。
- 只有两个非上游文件：`corpus_cache.rs`（IO shim，去掉对整套构建编排 `pipeline` 的依赖）与
  `embedded.rs`（把词表编译期嵌入）。两者 KDoc 都写清了「为什么可以不一样」。
- 上游自测随副本一起带过来（51 条），其中 1 条断言的是**上游仓目录布局**
  （`erbcc_version_reads_from_core_vm_source`），抽取后不适用，CI 显式 `--skip` 并留痕。

上游改了前端之后的标准动作：`sync.py` → `cargo test -p erbcc-lang` → `cargo test -p emuera-lsp`
→ 语料闸（若手上有语料）。

---

## 6. 构建

```bash
git clone https://github.com/Poboking/emuera-lsp && cd emuera-lsp
cargo build --release          # 产物 target/release/emuera-lsp
```

**不需要**兄弟仓、不需要 vendored 前端、不需要网络（首次拉依赖除外）。
外网依赖首次拉取走本机代理：

```bash
http_proxy=http://127.0.0.1:7890 https_proxy=http://127.0.0.1:7890 cargo build
```

---

## 7. 编辑器接入

**Zed** —— 用本仓的 `zed-extension/`（dev extension）：

```text
Zed → zed: install dev extension → 选 zed-extension/
```

细节与状态见 [`zed-extension/README.md`](zed-extension/README.md)（未在真机 Zed 上验证过 ABI，
发布到扩展市场前需要按官方文档走一遍）。

**Neovim**

```lua
vim.filetype.add({ extension = { erb = "erb", ERB = "erb" } })
vim.lsp.config("emuera_lsp", {
  cmd = { "/path/to/emuera-lsp" },
  filetypes = { "erb" },
  root_markers = { "emuera.config", "CSV", "ERB" },
  init_options = { debounceMs = 120 },
})
vim.lsp.enable("emuera_lsp")
```

**VS Code（通用 LSP 客户端扩展）**

```json
{
  "command": "/path/to/emuera-lsp",
  "languageId": "erb",
  "extensions": [".erb", ".ERB", ".erh", ".ERH"]
}
```

服务端自己找项目根：从工作区目录向上找含 `ERB/` 或 `CSV/` + `emuera.config` 的那一层；
找不到就退化成「无项目上下文」（词表可用，不做改名替换与 CSV 关键字）。

---

## 8. 测试

```bash
cargo test -p erbcc-lang -- --skip erbcc_version_reads_from_core_vm_source   # 语言前端（上游自测 51 条）
cargo test -p emuera-lsp                                                     # 判据层 + 线协议
cargo test -p emuera-lsp --test corpus -- --nocapture                        # 语料回归闸（需 ERATW_GAMEDIR）
```

- 线协议测试（`tests/wire.rs`）起**真进程**、手写 `Content-Length` 帧：初始化能力表、
  didOpen 诊断、增量编辑后诊断刷新、悬停、语义 token、文档符号。
- 语料闸（`tests/corpus.rs`）抽样 300 个真实文件，任何一条诊断即判红。它是环境变量门控的：
  没设 `ERATW_GAMEDIR` 会打印「跳过」并直接返回 —— 那不是绿，是**没跑**。

性能读数（可复现）：

```bash
cargo run --release --example bench   -- <游戏根> 300
cargo run --release --example parity  -- <游戏根> 400   # 旧口径 vs 编译器口径对照
cargo run --release --example profile -- <某个 ERB 文件> # 单文件分相耗时
python tests/e2e_real.py target/release/emuera-lsp <游戏根> <某个 ERB>  # 端到端
```

---

## 9. 已知边界（都带实测依据，不粉饰）

- **表达式层不校验**。语句解析器只把实参切成原文、不求值，所以 `PRINTL "未闭合` 这类**实参内部**
  的错误不会标红。天真地整行重词法在语料 400 文件上报出 3,608 条（2,730 条「全角空格」误报、
  232 条把 `'=` 运算符当成单引号字符串）；直接套 `expr::parse_arg_text_with` 更是 20,701 条。
  要补必须在**语句类别分派**下重词法 —— 那是编译器流水线内部的活，宁可缺也不误报。
- **CSV 形式的 ERD 表未接**。`*.erd` 已接（`SEMEN_MATRIX@2.ERD` 这类，补全 `NAME:关键字`），
  并与编译器 `KeywordTables::fold` 逐条对拍；但上游还把 `<CSV>/*.csv` 当 ERD 表的那条路径
  没有接 —— 本语料 `erd_names_by_index` 出现 0 次，且那条路径会把 `TRAIN.CSV` 这类系统关键字表
  误当用户变量表（`fold("TRAIN", …)` 折不出），接进来必然与编译器不一致。
- **格式化未实现**。ERB 没有权威格式化口径，宁可不做也不猜。
- **Zed 扩展未在真机验证**（见 §7）。
- 改名表的列映射已做（`RenameSpan` + `map_col_to_original`），但语句解析器的错误列几乎恒为 0
  （错误落在语句头），所以这条基础设施目前主要是防御性的 —— 将来接更细粒度诊断时不会踩坑。

---

## 10. 许可与出处

MIT。语言前端（词法器 / 逻辑行 / 语句解析 / 词表）来自 `eratw-android-port` 的
`tools/erbcc-rs`（其口径源自 Emuera 1.824 与 eraTW 4.981 的语义基线）。
改进语言前端请提到上游再 `sync.py` 同步 —— 这样引擎与编辑器才说同一种方言。
