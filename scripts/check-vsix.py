"""Validate the portable VSIX and optionally stage a copy with its checksum."""
from pathlib import Path
import hashlib
import json
import sys
import zipfile

editor = Path(__file__).resolve().parents[1] / "editors/vscode"
manifest = json.loads((editor/"package.json").read_text())
name = f'naxus-{manifest["version"]}.vsix'
archive = editor / name
with zipfile.ZipFile(archive) as z:
    allowed = {"[Content_Types].xml", "extension.vsixmanifest", "extension/LICENSE.txt",
               "extension/readme.md", "extension/package.json", "extension/out/extension.js",
               "extension/out/THIRD_PARTY.txt", "extension/syntaxes/naxus.tmLanguage.json",
               "extension/icons/naxus.svg", "extension/language-configuration.json"}
    assert sorted(z.namelist()) == sorted(allowed), z.namelist()
    for member in allowed:
        data = z.read(member)
        assert data and str(Path.home()).encode() not in data, member
        if member.endswith(".json"):
            json.loads(data)
    config = json.loads(z.read("extension/package.json"))
    assert config["publisher"] == "naxus-lang" and config["name"] == "naxus"
    assert config["version"] == manifest["version"] and config["main"] == "./out/extension.js"
    assert z.read("extension/LICENSE.txt") == (editor.parents[1]/"LICENSE").read_bytes()
    assert z.read("extension/out/extension.js") == (editor/"out/extension.js").read_bytes()
    assert b"vscode-languageclient " in z.read("extension/out/THIRD_PARTY.txt")
payload = archive.read_bytes()
digest = hashlib.sha256(payload).hexdigest()
print(name, digest)
if len(sys.argv) == 2:
    target = Path(sys.argv[1])
    target.mkdir(parents=True, exist_ok=True)
    (target/name).write_bytes(payload)
    (target/(name+".sha256")).write_text(f"{digest}  {name}\n")
