import * as path from "path";
import { workspace, ExtensionContext } from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} from "vscode-languageclient/node";

let client: LanguageClient | undefined;

export function activate(context: ExtensionContext): void {
  const config = workspace.getConfiguration("naxus");
  const configured = config.get<string>("languageServerPath")?.trim();
  const serverPath =
    configured ||
    path.join(context.extensionPath, "..", "..", "..", "target", "debug", "naxus-lsp");

  const serverOptions: ServerOptions = {
    run: { command: serverPath, transport: TransportKind.stdio },
    debug: { command: serverPath, transport: TransportKind.stdio },
  };

  const clientOptions: LanguageClientOptions = {
    documentSelector: [{ scheme: "file", language: "naxus" }],
    synchronize: {
      fileEvents: [
        workspace.createFileSystemWatcher("**/*.nx"),
        workspace.createFileSystemWatcher("**/naxus.toml"),
      ],
    },
  };

  client = new LanguageClient("naxus-lsp", "naxus Language Server", serverOptions, clientOptions);
  context.subscriptions.push({
    dispose: () => {
      void client?.stop();
    },
  });
  void client.start();
}

export function deactivate(): Promise<void> | undefined {
  if (!client) {
    return undefined;
  }
  return client.stop();
}