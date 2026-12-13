# VS Code 扩展（Emuera ERB）

薄客户端：把 `emuera-lsp` 拉起来挂到 `.ERB/.erb/.erh/.ERH` 上。**语义全在服务端**，
扩展里没有第二份词表或第二套判据。

```
vscode-extension/
  package.json                  语言/语法/配置项贡献 + languageclient 依赖
  language-configuration.json   行注释 `;`、括号对、注释缩进规则
  syntaxes/erb.tmLanguage.json  只覆盖词法形态（注释/字符串/数字/标签/# 声明）
  src/extension.ts              LanguageClient 启动 + 文件事件转发
```

## 安装（开发者本机）

```bash
# 1. 先装服务端二进制（二选一）
cargo install --path .                      # 装到 ~/.cargo/bin（通常已在 PATH）
# 或：cargo build --release，然后把 target/release/emuera-lsp 放进 PATH

# 2. 编扩展并打进 VS Code
cd vscode-extension
npm install
npm run compile
npx @vscode/vsce package --no-dependencies   # 产出 emuera-erb-0.1.0.vsix
code --install-extension emuera-erb-0.1.0.vsix
```

也可以用 F5 调试：在 VS Code 里打开 `vscode-extension/`，按 F5 起「Extension Development Host」，
再打开一个含 `ERB/` 的目录。`.vscode/launch.json` 与 `tasks.json` 已随扩展附带（preLaunchTask 会先
`npm run compile`）；`.vscodeignore` 保证打包时不带 `src/`、`node_modules/`、`out/**`。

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

`autoGuessEncoding` 能覆盖 UTF-8 / Shift-JIS 混排的语料；纯 CP932 项目直接写死 `shiftjis` 更稳。

## 与服务端能力的关系

| 能力 | 来源 |
|---|---|
| 诊断（push + pull） | 服务端（编译器 `StmtParser` + 逻辑行读取器 + FORM 串校验） |
| 补全 / 悬停 / 签名帮助 | 服务端 |
| 跳转 / 引用 / 重命名 / 文档符号 / 工作区符号 | 服务端（项目符号索引） |
| 语义高亮（指令/内建/变量族/CSV 关键字/宏…） | 服务端 semanticTokens |
| 注释 / 字符串 / 数字 / 标签的着色 | 本扩展的 TextMate 语法（semanticTokens 未覆盖时的兜底） |

## 状态

`package.json` / `language-configuration.json` / `tsconfig.json` / `extension.ts` 按
`vscode-languageclient@9` 的 API 写成；`npm install` 与打包需要在有 npm 的机器上跑一次。
本仓开发机未安装 VS Code，**扩展未在真机上验证**；服务端侧的协议行为已由 `tests/wire.rs`
（真进程 + 真帧）覆盖。
