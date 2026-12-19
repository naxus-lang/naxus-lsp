import { execFile } from "node:child_process";
import { constants, promises as fs } from "node:fs";
import { homedir } from "node:os";
import * as path from "node:path";
import { promisify } from "node:util";
import * as vscode from "vscode";
import { LanguageClient, TransportKind } from "vscode-languageclient/node";

const exec = promisify(execFile);
const serverName = "naxus-lsp";
const onPath = (name: string) => (process.env.PATH ?? "").split(path.delimiter)
  .filter(p => path.isAbsolute(p)).map(p => path.join(p, name));

async function executable(file: string): Promise<boolean> {
  try {
    await fs.access(file, constants.X_OK);
    return (await fs.stat(file)).isFile();
  } catch {
    return false;
  }
}

async function resolveServer(cwd: string, configured: string): Promise<string> {
  if (configured) {
    if (path.isAbsolute(configured) && await executable(configured)) return configured;
    throw new Error("Set naxus.languageServerPath to an absolute executable path.");
  }
  // GUI launches may not inherit the shell's PATH. Never install or trust tools here.
  const candidates = new Set([...onPath("mise"), path.join(homedir(), ".local/bin/mise"),
    "/opt/homebrew/bin/mise", "/usr/local/bin/mise"]);
  for (const mise of candidates) {
    if (!await executable(mise)) continue;
    let cli: string;
    try {
      const result = await exec(mise, ["which", "naxus"], {
        cwd, timeout: 5000, env: { ...process.env, MISE_OFFLINE: "1", MISE_NOT_FOUND_AUTO_INSTALL: "0" },
      });
      cli = result.stdout.trim();
    } catch {
      break;
    }
    if (!path.isAbsolute(cli)) break;
    const server = path.join(path.dirname(cli), serverName);
    if (await executable(server)) return server;
    throw new Error("The selected Naxus SDK lacks naxus-lsp. Update it with mise.");
  }
  for (const server of onPath(serverName)) {
    if (await executable(server)) return server;
  }
  throw new Error("Install the Naxus SDK with mise or set naxus.languageServerPath.");
}

let active: LanguageClient[] = [];
let pending = Promise.resolve();
let closing = false;

async function stop(): Promise<void> {
  const clients = active;
  active = [];
  await Promise.all(clients.map(client => client.dispose()));
}

export function activate(context: vscode.ExtensionContext): void {
  const output = vscode.window.createOutputChannel("Naxus");
  const watch = (glob: string) => {
    const watcher = vscode.workspace.createFileSystemWatcher(glob);
    context.subscriptions.push(watcher);
    return watcher;
  };
  const files = [watch("**/*.nx"), watch("**/naxus.toml")];

  async function start(folder?: vscode.WorkspaceFolder): Promise<void> {
    const first = vscode.workspace.textDocuments.find(d => d.languageId === "naxus" && d.uri.scheme === "file");
    const cwd = folder?.uri.fsPath ?? (first ? path.dirname(first.uri.fsPath) : homedir());
    const config = vscode.workspace.getConfiguration("naxus", folder?.uri);
    const command = await resolveServer(cwd, config.get<string>("languageServerPath", "").trim());
    output.appendLine("Starting " + command + " in " + cwd);
    const client = new LanguageClient("naxus", "Naxus", {
      command, transport: TransportKind.stdio, options: { cwd },
    }, {
      workspaceFolder: folder,
      outputChannel: output,
      documentSelector: [{ scheme: "file", language: "naxus",
        ...((vscode.workspace.workspaceFolders?.length ?? 0) > 1 && { pattern: cwd.replace(/[?*{}[\]]/g, "[$&]") + "/**/*.nx" }) }],
      synchronize: { fileEvents: files },
    });
    active.push(client);
    await client.start();
  }

  function restart(): Promise<void> {
    pending = pending.then(async () => {
      await stop();
      if (closing || !vscode.workspace.isTrusted) return;
      const folders = vscode.workspace.workspaceFolders?.filter(f => f.uri.scheme === "file");
      for (const folder of folders?.length ? folders : [undefined]) {
        try {
          await start(folder);
        } catch (error) {
          output.appendLine(String(error));
          void vscode.window.showErrorMessage("Naxus: " + String(error), "Settings", "Retry").then(action => {
            if (action === "Retry") void restart();
            if (action === "Settings") void vscode.commands.executeCommand(
              "workbench.action.openSettings", "naxus.languageServerPath");
          });
        }
      }
    }).catch(error => output.appendLine(String(error)));
    return pending;
  }

  const mise = watch("**/{mise.toml,.mise.toml}");
  context.subscriptions.push(output,
    vscode.commands.registerCommand("naxus.restartLanguageServer", restart),
    vscode.workspace.onDidGrantWorkspaceTrust(restart),
    vscode.workspace.onDidChangeWorkspaceFolders(restart),
    vscode.workspace.onDidChangeConfiguration(e => {
      if (e.affectsConfiguration("naxus.languageServerPath")) void restart();
    }),
    mise.onDidChange(restart), mise.onDidCreate(restart), mise.onDidDelete(restart));
  void restart();
}

export async function deactivate(): Promise<void> {
  closing = true;
  await pending;
  await stop();
}
