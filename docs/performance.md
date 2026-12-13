# 性能

所有读数都在本机（Windows，8 线程 rayon）用 release 构建实测；口径与命令见文末。

## 端到端（真项目根 + 真语料文件）

**52,709 行 / 2.3 MB 的压力文件**（`M_KOJO_K58_1_日常系コマンド.ERB`）：

```text
initialize: 425–508 ms · 能力 18 项 · 同步方式 2(incremental)
索引就绪：3.2–3.5 s（自进程启动）· 5,089 文件 / 136,100 条定义 / 125,249 个用户函数 · RSS 295–299 MB
didOpen → 诊断: 83–147 ms · 52,709 行 · 诊断 0 条
didChange → 诊断: 182–270 ms（含 120 ms 去抖）
textDocument/completion: 65–69 ms 首帧 → 4 ms 稳态 · 698 项
textDocument/diagnostic: 1 ms（pull 模型）
textDocument/semanticTokens/full: 133–189 ms / 643,750 token → 61–119 ms（缓存命中）
textDocument/semanticTokens/range（100 行）: 1–3 ms / 1,555 token
textDocument/semanticTokens/full/delta（未改动）: <1 ms / 空 edits
textDocument/codeLens: 0–2 ms（按客户端开）
textDocument/documentSymbol: 2 ms / 126 项
workspace/symbol: 64–74 ms / 200 项（普通）· 460–704 ms / 2,000 项 / 10 块（流式）
```

1,205 行的常规文件上：`didOpen` 诊断 2–3 ms、补全 2–8 ms、语义高亮 2–3 ms、文档符号 1 ms。

## 分层（`cargo run --release --example bench`）

| 项目 | 读数 |
|---|---|
| 项目上下文装载（config + 217 份 ERH 宏表 + 2,056 条改名表 + 3,891 条 CSV 关键字 + ERD） | 120–448 ms（一次性，随机器负载波动） |
| 单文件分析（逻辑行 + 语句解析 + FORM 校验 + 符号 + 调用点） | 472 行文件 **0.2–0.3 ms**；52,709 行 / 2.3 MB 文件 **~41 ms** |
| 其中分相（52k 行文件） | 逻辑行读取 7.5 ms · 语句解析 13.0 ms · 分词 9.6 ms · 改名 2.0 ms |
| 语义高亮整篇编码（52k 行 → 44,673 token） | 28.6 ms（按需触发；服务端按「版本 + 项目代数 + 索引规模」缓存） |
| 补全一次（行首，前缀过滤后） | **72 µs** |
| 悬停一次 | 1–2 µs |
| 全项目索引（5,089 文件 / 193 MB / 13.6 万条定义） | **2.2–5.0 s**（后台线程，启动时一次；随机器负载波动） |
| 进程常驻内存（索引 13.6 万条定义 + 12.5 万方法名后的 RSS） | **295–299 MB**（私有 290 MB 量级；函数名在「方法名表 / 定义表键 / 定义结构」三处各存一份，字符串 interning 能再省几十 MB，未做） |

**最大文件压力测试（52,709 行 / 2.3 MB，`M_KOJO_K58_1_日常系コマンド.ERB`）**

| 请求 | 首帧 | 稳态 |
|---|---|---|
| `completion`（行首） | 118 ms（含一次全文件重算） | **4 ms / 698 条** |
| `semanticTokens/full` | 189 ms / 643,750 token | 119 ms（缓存命中，剩克隆+序列化） |
| `semanticTokens/range`（可见区 100 行） | 3 ms | **1–2 ms / 1,555 token** |
| `semanticTokens/full/delta`（未改动） | — | **<1 ms / 空 edits**（省掉整篇 10 MB） |
| `codeLens`（VS Code 客户端或显式开启） | — | 0–2 ms（引用计数取自索引） |

> 空前缀时**不倾倒用户函数**：全项目 12 万 `@` 函数若一次回给客户端，实测补全从 0.07 s 涨到
> 1.16 s、响应 12.6 万条。现在空前缀只给指令/族头/局部变量，输入一个字符才走 `BTreeSet::range`
> 的前缀区间（上限 400 条）。大文件滚动时客户端应走 `semanticTokens/range`。

## 三条缓存与它们各自的失效条件

| 缓存 | 位置 | 失效键 |
|---|---|---|
| 按文件分析（诊断/符号/调用点） | `analyze.rs` | 文档版本 + 项目代数（config/改名表/宏表）+ 用户方法表规模 |
| 语义高亮整篇结果 | `server.rs::World::tokens` | 文档版本 + 项目代数 + 索引规模（files, definitions） |
| 跨文件内容（算 range 用） | `filecache.rs` | 文件 mtime；容量 96，满了整表清空 |

## 为什么没有做「按行增量诊断」

单文件分析是 O(行数) 且常数很小（52k 行 / 41 ms，键击时通常只有 1 行改动）。要做到「只重算
受影响的逻辑行」，必须在编辑中途重建 `[IF]/[SKIPSTART]` 预处理状态与 `{}` 连续块边界——
那是状态机级的改造，收益只在大文件连续输入时体现。当前用「去抖 + 全文件重算 + 缓存」已经让
按键延迟落在 1 帧内，故不做，留作后续优化。

## 复现命令

```bash
cargo run --release --example bench   -- <游戏根> 300
cargo run --release --example profile -- <某个 ERB 文件>        # 单文件分相耗时
python tests/e2e_real.py target/release/emuera-lsp <游戏根> <某个 ERB>
```
