# emuera-lsp

**Emuera ERB 的语言服务器。** 诊断判据直接来自编译器（`erbcc-rs` 的语句解析器），
不是「看起来像不像 ERB」的启发式；能力面覆盖补全、悬停、跳转、引用、重命名、文档/工作区符号、
语义高亮、折叠、签名帮助、选择范围与快速修复。

```text
语言协议：LSP over stdio · 位置口径 UTF-16 · 同步方式 incremental
实现：Rust（单线程主循环 + 后台索引线程 + 并行符号扫描）
语义真源：eratw-android-port 仓的 tools/erbcc-rs（同源编译器）
```

---

## 1. 为什么重写：上一版的诊断有 90% 是误报

上一版（v0.1）的诊断是「逐物理行跑词法器」。它在真实语料上会把**每一条赋值语句**标红
（`予期しない代入演算子'='`），因为它给词法器传了 `flag::NONE`，而 `=` 是否合法由
`flag::ASSIGNMENT` 决定（`erbcc-rs/src/lexer.rs:1063`）。同名问题还有两处：漏了
`CSV/_Rename.csv` 改名表（语料 17,600 处 `[[角色名]]`）与 ERH `#DEFINE` 宏表，以及
逐物理行切分绕过了编译器自己的 `{}` 连续块 / `[SKIPSTART]` 预处理状态机。

用同一批文件（语料 `eraTW4.981-261116-EAGLOV3`，4,517 个 ERB/ERH 等距抽样 400 个）实测：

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
| 悬停 | 局部 `#DIM` 变量 → 用户函数（含原型形参与定义位置）→ CSV 关键字 → 内建函数 → 指令 alias → 词法类别 | `features/hover.rs` |
| 定义跳转 | 跨文件（项目符号索引）+ 本文件 `$` 标签与 `#DIM` | `features/nav.rs` |
| 引用 / 高亮 | 跨文件调用点（索引里的 `CallSite`） | `features/nav.rs` |
| 重命名 | 全局函数改定义 + 全部调用点；`#DIM`/`$` 仅本文件 | `features/nav.rs` |
| 文档符号 | `@` 函数为父，`#DIM`/`#DEFINE` 为子 | `features/nav.rs` |
| 工作区符号 | 全项目 12 万条定义按前缀/子串检索 | `lang/index.rs` |
| 语义高亮 | 指令/内建/用户函数/变量族/CSV 关键字/局部变量/宏/字符串/数字/注释 | `features/semantic.rs` |
| 折叠 | 函数体、`[SKIPSTART]..[SKIPEND]`、连续注释块 | `features/nav.rs` |
| 签名帮助 | 用户原型形参名 + 内建函数元数；`activeParameter` 跟踪逗号 | `features/completion.rs` |
| 选择范围 | 词 → 行 → 所在函数 → 全文 | `features/nav.rs` |
| 快速修复 | 缺失函数/标签生成存根；拼错时按编辑距离改到相近定义 | `features/actions.rs` |

---

## 3. 架构

```text
src/
  text.rs        UTF-16 ↔ 字节 ↔ 行索引（全仓唯一的位置换算入口）
  doc.rs         文档表：增量编辑、版本号
  analyze.rs     按文件的分析缓存（版本 + 项目代数双键）
  lang/
    tables.rs    词表：编译期 include_str! 兄弟仓的 TSV（不复制、不手抄）
    config.rs    项目上下文：emuera.config 开关 / ERH 宏表 / _Rename.csv
    keywords.rs  CSV 关键字的可枚举投影（单测与 KeywordTables::fold 逐条对拍）
    lex.rs       逻辑行 → 语句解析 → 诊断/符号/调用点（+ 轻量分词）
    index.rs     项目级符号索引（rayon 并行，用户方法表引用计数增量维护）
  features/      能力实现（纯函数：(Ctx, Position) → 协议类型）
  server.rs      lsp-server 主循环：去抖、后台索引、结构体快照
```

三条纪律（写进代码注释，也写在这里）：

1. **位置一律 UTF-16 code unit**，换算只走 `text.rs`。上一版把字节长度当列宽，`@留琴动画样例`
   的跳转 range 会越过标签 3 倍长度。
2. **不手抄词表、不复刻判据**：诊断是编译器的结论，不是近似；CSV 关键字表自带
   「与 `KeywordTables::fold` 逐条对拍」的单测，漂了立刻红。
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

**分层（`cargo run --release --example bench`）**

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

## 5. 已知边界（都带实测依据，不粉饰）

- **表达式层不校验**。语句解析器只把实参切成原文，不求值；因此 `PRINTL "未闭合` 这类**实参内部**
  的错误不会标红。天真地整行重词法会在语料 400 文件上报出 3,608 条（其中 2,730 条是「全角空格」
  误报、232 条是 `'=` 运算符被当成单引号字符串），所以没有采用。真要补，必须在**语句类别分派**下
  重词法 —— 那是编译器流水线内部的活。
- **`[[改名]]` 的列会漂**。改名表把 `[[夢子]]` 换成 `88`，行内长度变化；诊断列按原行 clamp，
  极端情况下比真实字符位置偏左几列（不影响行号与判据）。
- **ERD 用户变量关键字表未接入**（`#DIM` 数组的 `NAME@dim` 名表），补全目前只给 CSV 系统族。
- **格式化未实现**。ERB 没有权威格式化口径，宁可不做也不猜。
- **Zed 需要一层扩展外壳**。Zed 的 LSP 必须由扩展注册语言与二进制；本仓今天能用的是
  Neovim / VS Code / 任何通用 LSP 客户端（见下节），Zed 扩展脚手架是下一步。

---

## 6. 构建

```bash
# 语义前端来自兄弟仓（同源编译器），clone 后需要把它们放在同一父目录：
#   <parent>/emuera-lsp
#   <parent>/eratw-安卓移植计划/eratw-android/tools/erbcc-rs
cargo build --release          # 产物 target/release/emuera-lsp
```

外网依赖首次拉取走本机代理：

```bash
http_proxy=http://127.0.0.1:7890 https_proxy=http://127.0.0.1:7890 cargo build
```

> 为什么不再 vendoring 词法前端：v0.1 把 `lexer.rs`/`tables.rs` 拷成 `vendor/erbcc-lang`，
> 只够跑词法 —— 而**语句解析器**（`stmt.rs`）与**逻辑行读取器**（`logical.rs`）才是有价值的那一半，
> 它们牵动半个编译器，不可能拷。拷贝带来的是「两份词表漂移」，不是独立性。现在的口径：
> 直接 path 依赖 `erbcc-rs`，编译器改一行，LSP 下次编译自动跟上；找不到文件是**编译期**错误。

---

## 7. 编辑器接入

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
cargo test --lib            # 判据层单测（位置换算 / 词表 / 分析 / 能力 / 索引）
cargo test --test wire      # 线协议集成：起真进程，手写 Content-Length 帧
cargo test --test corpus    # 语料回归闸（零诊断），需 ERATW_GAMEDIR
```

语料闸是环境变量门控的：

```bash
ERATW_GAMEDIR=/path/to/eraTW4.981-261116-EAGLOV3 cargo test --test corpus -- --nocapture
```

没设变量时它会打印「跳过」并直接返回 —— 这不是绿，是**没跑**。CI 里要跑闸就必须给变量。

性能读数（可复现）：

```bash
cargo run --release --example bench   -- /path/to/eraTW4.981-261116-EAGLOV3 300
cargo run --release --example parity  -- /path/to/eraTW4.981-261116-EAGLOV3 400   # 旧口径 vs 编译器口径对照
cargo run --release --example profile -- /path/to/some/file.ERB                   # 单文件分相耗时
```

---

## 9. 许可与出处

MIT。词法器 / 语句解析器 / 词表来自 `eratw-android-port` 的 `tools/erbcc-rs`
（其口径源自 Emuera 1.824 与 eraTW 4.981 的语义基线）。改进语言前端请提到上游再同步 —— 这样
引擎与编辑器才说同一种方言。
