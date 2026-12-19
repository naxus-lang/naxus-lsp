"""Run the installed VSIX in fresh macOS editor profiles using a temporary mise SDK."""
from pathlib import Path
from tempfile import TemporaryDirectory
import hashlib
import json
import os
import shutil
import subprocess
import sys

archive, vsix = [Path(p).resolve() for p in sys.argv[1:3]]
apps = {"code": ("Visual Studio Code", "Electron"), "cursor": ("Cursor", "Cursor")}
mise = shutil.which("mise")
for editor in sys.argv[3:] or apps:
    name, binary = apps[editor]
    contents = Path(f"/Applications/{name}.app/Contents")
    cli = contents/"Resources/app/bin"/editor
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        project = base/"demo"
        src = project/"src"
        src.mkdir(parents=True)
        (project/"naxus.toml").write_text('name = "demo"\nversion = "0.1.0"\n')
        (src/"main.nx").write_text("""import { GreetingService } from './greeting-service.nx';
class App {
  constructor(private greeting: GreetingService) {}
  run() { return this.greeting.choose(1, this.greeting.text()); }
}
""")
        (src/"greeting-service.nx").write_text("""class GreetingService {
  text() { return "Hello"; }
  choose(id: int, other: string): string { return other; }
}
""")
        version = archive.name[len("naxus-"):-len("-macos-arm64.tar.gz")]
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        (project/"mise.toml").write_text(
            f'[tools."http:naxus"]\nversion = "{version}"\nurl = "{archive.as_uri()}"\n'
            f'checksum = "sha256:{digest}"\nbin_path = "bin"\n')
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("VSCODE_", "MISE_", "ELECTRON_", "CURSOR_"))}
        for key in ["DATA", "CACHE", "CONFIG", "STATE"]:
            env[f"MISE_{key}_DIR"] = str(base/key)
        env.update(MISE_OFFLINE="1", MISE_NOT_FOUND_AUTO_INSTALL="0",
                   PATH=str(Path(mise).parent)+":/usr/bin:/bin:/usr/sbin:/sbin")
        def run(*args):
            return subprocess.run(args, env=env, cwd=project, timeout=95,
                                  capture_output=True, text=True)
        for action in ("trust", "install"):
            result = run(mise, action)
            assert result.returncode == 0, result.stderr
        flags = ["--user-data-dir="+str(base/"user"), "--extensions-dir="+str(base/"ext")]
        result = run(cli, *flags, "--install-extension", vsix, "--force")
        assert result.returncode == 0, (result.stdout, result.stderr)
        result = run(cli, *flags, "--list-extensions", "--show-versions")
        assert "naxus-lang.naxus@" in result.stdout, (result.stdout, result.stderr)
        print(name, result.stdout.strip(), flush=True)
        probe = base/"probe"
        probe.mkdir()
        (probe/"package.json").write_text(json.dumps(dict(
            name="naxus-probe", publisher="local", version="0.0.1", engines=dict(vscode="^1.85.0"))))
        test = probe/"index.js"
        shutil.copyfile(Path(__file__).with_name("editor-host.cjs"), test)
        result = run(contents/"MacOS"/binary, *flags, "--skip-welcome", "--skip-release-notes",
                     "--disable-workspace-trust", "--disable-updates", "--disable-telemetry",
                     "--extensionDevelopmentPath="+str(probe), "--extensionTestsPath="+str(test), project)
        if result.returncode or not (project/"host-ok").exists():
            if (project/"host-error").is_file():
                print((project/"host-error").read_text())
            else:
                print("exit code", result.returncode, result.stdout[-1800:], result.stderr[-1500:])
            for log in (base/"user/logs").rglob("*Naxus*.log"):
                print(log.read_text()[-1200:])
            raise SystemExit(f"{editor} host test failed")
        print((project/"host-ok").read_text(), "grammar and language server OK", flush=True)
