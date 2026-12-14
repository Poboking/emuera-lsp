// VS Code 侧的 LSP 客户端 —— 只做「把 emuera-lsp 拉起来并挂到 ERB 文件上」。
//
// 取舍：**不在扩展里实现任何 ERB 语义**。诊断/补全/跳转/高亮全在服务端（判据来自编译器），
// 扩展里再写一份就是第二份真相。这里只负责：找二进制、传 debounceMs、把文件变更事件转给服务端。
//
// 注意导入来源：`workspace` / `window` / `ExtensionContext` 来自 `vscode` 本体，
// `LanguageClient` 一族才来自 `vscode-languageclient/node`。混在一起会在 tsc 阶段报 TS2305。
import { workspace, window, env, Uri, ExtensionContext } from 'vscode';
import {
    LanguageClient,
    LanguageClientOptions,
    ServerOptions,
    TransportKind,
} from 'vscode-languageclient/node';

let client: LanguageClient | undefined;

export async function activate(context: ExtensionContext): Promise<void> {
    const cfg = workspace.getConfiguration('emueraLsp');
    const command = cfg.get<string>('serverPath') || 'emuera-lsp';
    const debounceMs = cfg.get<number>('debounceMs') ?? 120;

    const serverOptions: ServerOptions = {
        command,
        args: [],
        transport: TransportKind.stdio,
    };

    const clientOptions: LanguageClientOptions = {
        documentSelector: [{ scheme: 'file', language: 'erb' }],
        initializationOptions: { debounceMs },
        synchronize: {
            // 项目索引要在文件增删改后刷新：把变更事件交给服务端（它自己决定重建范围）
            fileEvents: workspace.createFileSystemWatcher('**/*.{erb,ERB,erh,ERH,erd,ERD,csv,CSV}'),
        },
        outputChannel: window.createOutputChannel('Emuera ERB'),
    };

    client = new LanguageClient('emuera-lsp', 'Emuera ERB', serverOptions, clientOptions);

    try {
        await client.start();
        context.subscriptions.push({ dispose: () => { void client?.stop(); } });
    } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        const pick = await window.showErrorMessage(
            `emuera-lsp 启动失败：${msg}`,
            '查看安装说明',
        );
        if (pick === '查看安装说明') {
            void env.openExternal(Uri.parse('https://github.com/Poboking/emuera-lsp#vscode'));
        }
        throw e;
    }
}

export function deactivate(): Promise<void> | undefined {
    return client?.stop();
}
