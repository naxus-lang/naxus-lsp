// Runs in an isolated extension test host against the installed VSIX.
const vscode = require("vscode");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

async function eventually(check, name) {
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline) {
    const result = await check();
    if (result) return result;
    await new Promise(resolve => setTimeout(resolve, 150));
  }
  throw new Error("Timed out waiting for " + name);
}

async function grammar(extension) {
  const modules = path.join(vscode.env.appRoot, "node_modules");
  const tm = require(path.join(modules, "vscode-textmate"));
  const onig = require(path.join(modules, "vscode-oniguruma"));
  await onig.loadWASM(fs.readFileSync(path.join(modules, "vscode-oniguruma/release/onig.wasm")));
  const file = path.join(extension.extensionPath, extension.packageJSON.contributes.grammars[0].path);
  const registry = new tm.Registry({
    onigLib: Promise.resolve(onig),
    loadGrammar: async () => tm.parseRawGrammar(fs.readFileSync(file, "utf8"), file),
  });
  const grammar = await registry.loadGrammar("source.naxus");
  const scopes = grammar.tokenizeLine('@Test() async run() { Expect.equal("a", "b"); }').tokens.flatMap(t => t.scopes);
  for (const kind of ["entity.name.function.decorator", "keyword.control", "support.class.builtin", "string.quoted.double"]) {
    assert.ok(scopes.includes(kind + ".naxus"), kind);
  }
  registry.dispose();
}

exports.run = async () => {
  const ext = vscode.extensions.getExtension("naxus-lang.naxus");
  assert.ok(ext, "VSIX not installed");
  await grammar(ext);
  const root = vscode.workspace.workspaceFolders[0].uri;
  const uri = vscode.Uri.joinPath(root, "src", "main.nx");
  const doc = await vscode.workspace.openTextDocument(uri);
  const editor = await vscode.window.showTextDocument(doc);
  assert.equal(doc.languageId, "naxus");
  const source = doc.getText();
  const at = text => doc.positionAt(source.indexOf(text) + text.length);
  const execute = (name, pos) => vscode.commands.executeCommand("vscode.execute" + name + "Provider", uri, pos);
  const definition = async () => (await execute("Definition", at("greeting.te")))?.some(loc =>
    (loc.uri ?? loc.targetUri).fsPath.endsWith("greeting-service.nx"));
  await eventually(definition, "definition");
  const items = await execute("CompletionItem", at("greeting."));
  assert.ok(items.items.some(x => (x.label.label ?? x.label) === "text"));
  assert.ok((await execute("Hover", at("greeting.te"))).length);
  const sig = await execute("SignatureHelp", at("choose(1, "));
  assert.equal(sig.activeParameter, 1);
  const errors = () => vscode.languages.getDiagnostics(uri).filter(d => d.source === "naxus");
  const replace = async text => {
    assert.ok(await editor.edit(edit => edit.replace(new vscode.Range(doc.positionAt(0), doc.positionAt(doc.getText().length)), text)));
    assert.ok(await doc.save());
  };
  await replace(source.replace("choose(1,", "unknown(1,"));
  await eventually(() => errors().length, "saved semantic error");
  await replace(source);
  await eventually(() => !errors().length, "diagnostic clearing");
  await vscode.commands.executeCommand("naxus.restartLanguageServer");
  await eventually(definition, "restart");
  fs.writeFileSync(path.join(root.fsPath, "host-ok"), vscode.env.appName + " " + vscode.version);
};

const probe = exports.run;
exports.run = async () => {
  try { await probe(); }
  catch (error) {
    fs.writeFileSync(path.join(vscode.workspace.workspaceFolders[0].uri.fsPath, "host-error"), String(error.stack));
    throw error;
  }
};
