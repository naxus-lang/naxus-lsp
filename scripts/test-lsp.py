"""Exercise a real stdio language server, including installed SDK discovery."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
from urllib.parse import unquote, urlparse

signal.alarm(45)
binary = Path(sys.argv[1]).resolve()
main = """import { GreetingService } from '@app/greeting-service';
class App {
  constructor(private greeting: GreetingService) {}
  run() {
    let value = this.greeting.text();
    return this.greeting.choose(1, value);
  }
}
"""
service = """class GreetingService {
  text() { return "Hello"; }
  choose(id: int, other: string): string { return other; }
}
"""
suite = """import { Test, Expect, Mock } from '@naxus/test';
import { GreetingService } from '@app/greeting-service';
class GreetingServiceTest {
  constructor(@Mock() private greeting: GreetingService) {}
  @Test() checks() { Expect.equal(1, 1); }
}
"""


def exercise(server, root, packages):
    diagnostics = {}
    serial = 0

    def send(method, params, request=False):
        nonlocal serial
        msg = dict(jsonrpc="2.0", method=method)
        if params is not None:
            msg["params"] = params
        if request:
            serial += 1
            msg["id"] = serial
        body = json.dumps(msg).encode()
        server.stdin.write(f'Content-Length: {len(body)}\r\n\r\n'.encode() + body)
        server.stdin.flush()
        if request:
            while True:
                reply = read()
                if reply.get("id") == serial:
                    assert "error" not in reply, reply
                    return reply["result"]

    def read():
        headers = {}
        while (line := server.stdout.readline()) != b'\r\n':
            assert line, "unexpected EOF"
            key, value = line.split(b':', 1)
            headers[key.lower()] = value.strip()
        msg = json.loads(server.stdout.read(int(headers[b'content-length'])))
        if msg.get("method") == "textDocument/publishDiagnostics":
            p = msg["params"]
            diagnostics[p["uri"]] = p["diagnostics"]
        return msg

    def wait(path):
        while path.as_uri() not in diagnostics:
            read()
        return diagnostics[path.as_uri()]

    def opened(path, text):
        path.write_text(text)
        send("textDocument/didOpen", dict(textDocument=dict(
            uri=path.as_uri(), text=text, languageId="naxus", version=1)))
        return wait(path)

    def query(kind, file, text, marker):
        prefix, suffix = marker.split('|')
        before = text[:text.index(prefix + suffix) + len(prefix)]
        pos = dict(line=before.count('\n'),
                   character=len(before.split('\n')[-1].encode("utf-16-le")) // 2)
        return send("textDocument/" + kind,
                    dict(textDocument=dict(uri=file.as_uri()), position=pos), True)

    def labels(*args):
        return {item["label"] for item in query("completion", *args) or []}

    caps = send("initialize", dict(capabilities={}, rootUri=root.as_uri()), True)["capabilities"]
    assert all(caps[k + "Provider"] for k in ("definition", "completion", "hover", "signatureHelp"))
    send("initialized", {})
    (root/'naxus.toml').write_text('name = "demo"\nversion = "0.1.0"\n[paths]\n"@app" = "src"\n')
    src = root/'src'
    src.mkdir()
    app = src/'main.nx'
    dep = src/'greeting-service.nx'
    dep.write_text(service)
    errors = opened(app, main)
    assert not errors, errors
    for marker, file, line in [("import { G|reetingService", dep, 0),
                               ("@app/g|reeting", dep, 0), ("greeting.t|ext", dep, 1),
                               ("this.g|reeting", app, 2), ("1, v|alue", app, 4)]:
        result = query("definition", app, main, marker)
        assert result and result[0]["uri"] == file.as_uri(), (marker, result)
        assert result[0]["range"]["start"]["line"] == line, result
    assert labels(app, main, "greeting.|text") == {"text", "choose"}
    assert "greeting" in labels(app, main, "this.|greeting")
    assert "greeting-service" in labels(app, main, "@app/|greeting")
    tip = query("hover", app, main, "1, v|alue")
    assert "value: string" in str(tip), tip
    sig = query("signatureHelp", app, main, "choose(1, |value")
    assert sig["activeParameter"] == 1 and "other: string" in str(sig), sig

    test = src/'greeting-service.test.nx'
    bad = suite.replace('1, 1', '1, ')
    assert opened(test, bad)
    assert not opened(dep, service)
    assert diagnostics[test.as_uri()], diagnostics
    diagnostics.pop(test.as_uri())
    test.write_text(suite)
    send("textDocument/didChange", dict(textDocument=dict(uri=test.as_uri(), version=2),
                                        contentChanges=[dict(text=suite)]))
    send("textDocument/didSave", dict(textDocument=dict(uri=test.as_uri())))
    errors = wait(test)
    assert not errors, errors
    assert "equal" in labels(test, suite, "Expect.|equal")
    assert "Expect" in labels(test, suite, "{ |Test")
    assert "TestApp" not in labels(test, suite, "{ |Test")
    assert "Test" in labels(test, suite, "@|Test")
    send("textDocument/didClose", dict(textDocument=dict(uri=dep.as_uri())))
    diagnostics.pop(app.as_uri(), None)
    manifest = root/"naxus.toml"
    original = manifest.read_text()
    for text, invalid in [(original.replace('"src"', '"missing"'), True), (original, False)]:
        manifest.write_text(text)
        send("workspace/didChangeWatchedFiles", dict(changes=[dict(uri=manifest.as_uri(), type=2)]))
        assert bool(wait(app)) == invalid, diagnostics
        diagnostics.pop(app.as_uri())
    http = main.replace("GreetingService", "HttpOptions").replace("@app/greeting-service", "@naxus/http")
    http = http.replace("let value = this.greeting.text();", 'this.greeting.bind("localhost");')
    http = http.replace("this.greeting.choose(1, value)", '"ok"')
    send("textDocument/didChange", dict(textDocument=dict(uri=app.as_uri(), version=2),
                                        contentChanges=[dict(text=http)]))
    assert "http" in labels(app, http, "@naxus/|http")
    assert "test" not in labels(app, http, "@naxus/|http")
    assert "HttpOptions" in labels(app, http, "import { |Http")
    loc = query("definition", app, http, "greeting.b|ind")
    assert loc and Path(unquote(urlparse(loc[0]["uri"]).path)) == (packages/'@naxus/http/http-options.nx').resolve(), loc
    # Unsaved positions use UTF-16, including astral characters before the declaration.
    changed = main.replace("let value", 'let other = "𠮷"; let value')
    send("textDocument/didChange", dict(textDocument=dict(uri=app.as_uri(), version=3),
                                        contentChanges=[dict(text=changed)]))
    loc = query("definition", app, changed, "1, v|alue")
    expected = len(changed.splitlines()[4].split("value")[0].encode("utf-16-le")) // 2
    assert loc[0]["range"]["start"]["character"] == expected, loc
    analyzer = os.environ.get("NAXUS_ANALYZER")
    if any((binary.parents[1] / f"lib/naxus-editor-{v}").is_file() for v in ("v1", "v2")):
        analyzer = binary.with_name("naxus")
    elif analyzer and Path(analyzer).name == "naxus-editor":
        # The isolated editor only serves the editor protocol. Compare its
        # diagnostics with the public check command in the same SDK.
        analyzer = Path(analyzer).with_name("naxus")
    if analyzer:
        # Two dirty documents participate in a single compiler graph. Never
        # write the buffer into the workspace to satisfy a navigation query.
        shifted = "\n" + service
        send("textDocument/didOpen", dict(textDocument=dict(
            uri=dep.as_uri(), text=shifted, languageId="naxus", version=2)))
        loc = query("definition", app, changed, "greeting.t|ext")
        assert loc[0]["range"]["start"]["line"] == 2, loc
        incomplete = changed.replace("this.greeting.text()", "this.greeting.")
        send("textDocument/didChange", dict(textDocument=dict(uri=app.as_uri(), version=4),
                                            contentChanges=[dict(text=incomplete)]))
        assert labels(app, incomplete, "this.greeting.|;") == {"text", "choose"}
        send("textDocument/didChange", dict(textDocument=dict(uri=app.as_uri(), version=5),
                                            contentChanges=[dict(text=changed)]))
        invalid = shifted.replace('return "Hello";', 'let x = "𠮷"; return ;')
        diagnostics.pop(dep.as_uri(), None)
        send("textDocument/didChange", dict(textDocument=dict(uri=dep.as_uri(), version=3),
                                            contentChanges=[dict(text=invalid)]))
        while not diagnostics.get(dep.as_uri()):
            read()
        index = invalid.index("return ;") + len("return ")
        column = len(invalid[:index].splitlines()[-1].encode("utf-16-le")) // 2
        at = diagnostics[dep.as_uri()][0]["range"]["start"]
        assert at == dict(line=2, character=column), at
        assert dep.read_text() == service and app.read_text() == main
        send("textDocument/didClose", dict(textDocument=dict(uri=dep.as_uri())))
        semantic = 'class App {\n  run() { let tag = "𠮷"; return missing; }\n}\n'
        with tempfile.TemporaryDirectory() as scratch:
            other = Path(scratch) / "main.nx"
            other.write_text(semantic)
            cli = subprocess.run([analyzer, "check", other], text=True, capture_output=True)
            assert cli.returncode == 1, cli
            _, row, scalar, message = cli.stdout.splitlines()
        diagnostics.pop(app.as_uri(), None)
        send("textDocument/didChange", dict(textDocument=dict(uri=app.as_uri(), version=6),
                                            contentChanges=[dict(text=semantic)]))
        while not diagnostics.get(app.as_uri()) or diagnostics[app.as_uri()][0]["message"] != message:
            read()
        first = diagnostics[app.as_uri()][0]
        prefix = semantic.splitlines()[int(row) - 1][:int(scalar) - 1]
        assert first["range"]["start"] == dict(line=int(row) - 1, character=len(prefix.encode("utf-16-le")) // 2)
        assert app.read_text() == main
    # The saved line is shorter. Only the current buffer has this astral character.
    broken = 'class App {\n  run() { let label = "𠮷"; let x = ; return 0.0; }\n}\n'
    diagnostics.pop(app.as_uri(), None)
    send("textDocument/didChange", dict(textDocument=dict(uri=app.as_uri(), version=7),
                                        contentChanges=[dict(text=broken)]))
    errors = wait(app)
    assert len(errors) == 1, errors
    assert errors[0]["range"] == dict(start=dict(line=1, character=36),
                                      end=dict(line=1, character=37)), errors
    send("shutdown", None, True)
    send("exit", None)


with tempfile.TemporaryDirectory() as temp:
    root = Path(temp).resolve()
    packages = binary.parents[1]/'packages'
    if len(sys.argv) == 3:
        packages = Path(sys.argv[2]).resolve()/'packages'
        (root/'packages').symlink_to(packages, target_is_directory=True)
    with subprocess.Popen([binary], cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as server:
        try:
            exercise(server, root, packages)
            server.stdin.close()
            assert server.wait(timeout=5) == 0
        finally:
            if server.poll() is None:
                server.kill()
print("LSP stdio OK: diagnostics, navigation, completion, hover, signature help, SDK imports")
