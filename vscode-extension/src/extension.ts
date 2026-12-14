// VS Code 侧的 LSP 客户端 —— 只做「把 emuera-lsp 拉起来并挂到 ERB 文件上」。
//
// 取舍：**不在扩展里实现任何 ERB 语义**。诊断/补全/跳转/高亮全在服务端（判据来自编译器），
// 扩展里再写一份就是第二份真相。这里只负责：找二进制、传 debounceMs、把文件变更事件转给服务端。
//
// 两个真机踩过的坑（都写进代码，别再踩）：
// 1. `ServerOptions` 的**对象**形式（{ command, args, transport, options }）在本机 VS Code 1.150
//    上表现为「连接立刻被 dispose」——子进程根本没起来。改成**工厂函数**形式后正常，
//    且能在 spaw n 失败时接住 stderr 与 error（对象形式会把它们吞掉）。
// 2. 只按 `language: 'erb'` 过滤文档不行：社区流行的 `erabasic-emee` 把 `.erb` 注册成了语言
//    id `erabasic`，谁先注册谁说了算 ⇒ 我们的服务端在那些用户机器上永远不启动。
//    改用**文件模式**选择器（不依赖语言 id），并按「工作区里有 ERB/ 或已打开 ERB 文件」决定是否启动。
import { workspace, window, env, Uri, ExtensionContext } from 'vscode';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import * as cp from 'child_process';
import { LanguageClient, LanguageClientOptions, ServerOptions } from 'vscode-languageclient/node';

let client: LanguageClient | undefined;

/// 启动期诊断日志。语言服务起不来时，「到底在找哪个二进制、报了什么」必须有地方可查 ——
/// 只弹一个对话框会把现场丢掉。写到系统临时目录，不影响用户工作区。
const TRACE = `${os.tmpdir()}/emuera-lsp-ext.log`;

function trace(msg: string): void {
    try {
        fs.appendFileSync(TRACE, `${new Date().toISOString()} ${msg}\n`);
    } catch {
        /* 写不了日志不影响主流程 */
    }
}

/// 工作区里是否存在 Emuera 项目（`ERB/` 或 `CSV/` + 配置文件）。
function hasEmueraProject(): boolean {
    const folders = workspace.workspaceFolders ?? [];
    for (const f of folders) {
        const root = f.uri.fsPath;
        if (fs.existsSync(path.join(root, 'ERB'))) {
            return true;
        }
        if (fs.existsSync(path.join(root, 'CSV')) && fs.existsSync(path.join(root, 'emuera.config'))) {
            return true;
        }
    }
    return false;
}

function hasOpenErbDocument(): boolean {
    return workspace.textDocuments.some((d) => /\.er[hb]$/i.test(d.fileName));
}

export async function activate(context: ExtensionContext): Promise<void> {
    const cfg = workspace.getConfiguration('emueraLsp');
    const command = cfg.get<string>('serverPath') || 'emuera-lsp';
    const debounceMs = cfg.get<number>('debounceMs') ?? 120;

    // 启动闸：没有 ERB 项目、也没有打开 ERB 文件 ⇒ 什么都不做（避免在无关工作区白起进程）。
    if (!hasEmueraProject() && !hasOpenErbDocument()) {
        trace(`activate skipped: 无 ERB 项目（command=${command}）`);
        return;
    }
    trace(`activate command=${command} debounceMs=${debounceMs}`);

    // 工厂形式：能接住 spawn 错误与子进程 stderr（对象形式会把它们吞掉，只报「connection disposed」）。
    const serverOptions: ServerOptions = async () => {
        const child = cp.spawn(command, [], {
            stdio: ['pipe', 'pipe', 'pipe'],
            windowsHide: true,
            env: { ...process.env, EMUERA_LSP_LOG: TRACE },
        });
        child.on('error', (e: Error) => trace(`spawn error: ${e.message}（command=${command}）`));
        child.stderr?.on('data', (buf: Buffer) => trace(`server stderr: ${buf.toString().trimEnd()}`));
        return child;
    };

    const clientOptions: LanguageClientOptions = {
        // 按**文件模式**选文档：不依赖 `language` id，别人把 `.erb` 注册成什么语言都不影响我们。
        documentSelector: [{ scheme: 'file', pattern: '**/*.{erb,ERB,erh,ERH,erd,ERD}' }],
        initializationOptions: { debounceMs },
        synchronize: {
            fileEvents: workspace.createFileSystemWatcher('**/*.{erb,ERB,erh,ERH,erd,ERD,csv,CSV}'),
        },
        outputChannel: window.createOutputChannel('Emuera ERB'),
    };

    client = new LanguageClient('emuera-lsp', 'Emuera ERB', serverOptions, clientOptions);

    try {
        await client.start();
        trace('client started');
        context.subscriptions.push({ dispose: () => { void client?.stop(); } });
    } catch (e) {
        const msg = e instanceof Error ? `${e.message}\n${e.stack ?? ''}` : String(e);
        trace(`start failed: ${msg}`);
        const pick = await window.showErrorMessage(`emuera-lsp 启动失败：${msg}`, '查看安装说明');
        if (pick === '查看安装说明') {
            void env.openExternal(Uri.parse('https://github.com/Poboking/emuera-lsp#vscode'));
        }
        throw e;
    }
}

export function deactivate(): Promise<void> | undefined {
    trace('deactivate');
    return client?.stop();
}
