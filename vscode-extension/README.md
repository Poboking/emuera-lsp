# VS Code 扩展（Emuera ERB）

薄客户端：把 `emuera-lsp` 拉起来挂到 `.ERB/.erb/.erh/.ERH/.erd` 上。**语义全在服务端**，
扩展里没有第二份词表或第二套判据。

```
package.json                  语言/语法/配置贡献 + languageclient 依赖
language-configuration.json   行注释 `;`、括号对、注释缩进规则
syntaxes/erb.tmLanguage.json  只覆盖词法形态（注释/字符串/数字/标签/# 声明）
src/extension.ts              LanguageClient 启动 + 文件事件转发
```

## 安装（开发者本机）

```bash
# 1. 装服务端二进制（二选一）
cargo install --path .                      # 装到 ~/.cargo/bin（通常已在 PATH）
# 或：cargo build --release，再把 target/release 放进 PATH

# 2. 编扩展并打进 VS Code
cd vscode-extension
npm install && npm run compile
npx @vscode/vsce package            # 产出 emuera-erb-0.1.0.vsix
code --install-extension emuera-erb-0.1.0.vsix
```

`.vscode/launch.json` 与 `tasks.json` 随扩展附带（F5 起「Extension Development Host」，
preLaunchTask 会先 `npm run compile`）；`.vscodeignore` 保证打包不带 `src/`、`out/**/*.map`。

## 配置项

| 设置 | 默认 | 说明 |
|---|---|---|
| `emueraLsp.serverPath` | `emuera-lsp` | 二进制路径；默认从 `PATH` 找 |
| `emueraLsp.debounceMs` | `120` | 按键后多久跑诊断；超大文件可调到 200–300 |
| `emueraLsp.trace.server` | `off` | LSP 报文跟踪（排障） |

## ⚠️ 中文/日文乱码必读：先设文件编码

eraTW 语料的 `.ERB` 大多是 **Shift-JIS（CP932）**。VS Code 默认按 UTF-8 打开会乱码，
**而语言服务收到的是编辑器解码后的文本 —— 乱码等于喂给编译器的判据全错**（会到处报
`予期しない文字`）。请在打开项目前设置：

```jsonc
// .vscode/settings.json（推荐随项目放）
{
  "files.encoding": "shiftjis",
  "files.autoGuessEncoding": true
}
```

## 三条真机踩过的坑（都已在代码里规避）

1. **和 `erabasic-emee` 等扩展抢 `.erb`**。社区的 `erabasic-emee` 把 `.erb` 注册成语言 id
   `erabasic`，谁先注册谁说了算 ⇒ 只按 `language: 'erb'` 过滤就永远不会激活。
   现在用**文件模式**选择器 `**/*.{erb,ERB,erh,ERH,erd,ERD}`（与语言 id 无关），
   并按「工作区里有 `ERB/` 或已打开 ERB 文件」决定是否启动（`onStartupFinished`）。
2. **`ServerOptions` 的对象形式会让连接立刻 dispose**（本机 VS Code 1.150 实测：子进程没起来，
   只看到 `Pending response rejected since connection got disposed`）。改成工厂函数形式，
   并把子进程 stderr 与 spawn 错误一起写进日志。
3. **工作区信任（Restricted Mode）**：未信任的工作区里 VS Code 不运行第三方扩展，
   表现就是「装了但什么也没发生」。信任工作区（或用 `--disable-workspace-trust` 启动）即可。

## 排障：日志在哪

扩展与语言服务写同一份日志（服务端由 `EMUERA_LSP_LOG` 指向）：

```
%TEMP%\emuera-lsp-ext.log
```

里面有：读到的 `serverPath`、子进程 pid、spawn 错误、服务端 stderr、客户端是否启动成功。
排障第一条命令是服务端自检：

```bash
emuera-lsp --doctor <游戏根>    # 项目根 / 源文件数 / 装载耗时 / 宏表 / 改名表 / 关键字
```

## 与服务端能力的关系

| 能力 | 来源 |
|---|---|
| 诊断（push + pull） | 服务端（编译器 `StmtParser` + 逻辑行读取器 + FORM 串校验） |
| 补全 / 悬停 / 签名帮助 / 调用层级 | 服务端 |
| 跳转 / 引用 / 重命名 / 文档符号 / 工作区符号 | 服务端（项目符号索引） |
| 语义高亮（指令/内建/变量族/CSV 关键字/宏…） | 服务端 semanticTokens（全文 + 区间 + delta） |
| 注释 / 字符串 / 数字 / 标签的着色 | 本扩展的 TextMate 语法（semanticTokens 未覆盖时兜底） |

## 验证记录（本机 VS Code 1.150.0 / Windows）

- `npm install` → `tsc` 零错误；`vsce package` 产出 **323 文件 / 474 KB** 的 vsix。
- `code --install-extension` 安装成功，注册表条目与目录结构正确。
- 隔离 profile + 信任工作区启动后：扩展激活 → 拉起 `emuera-lsp` 子进程（pid 见日志）→
  `client started`；服务端同一份日志里打了 `start pid=… args=[]`。
