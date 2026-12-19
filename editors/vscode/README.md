# Naxus for VS Code and Cursor

Install the matching Naxus SDK with mise on Apple Silicon macOS. Choose **Extensions → Install from VSIX…**, select this release's VSIX and open a trusted project containing a simple `naxus.toml` file. Open an `.nx` file to enable diagnostics, completion, Go to Definition, hover and signature help. Save changes for full project and test diagnostics.

The extension uses the language server next to the CLI selected by mise, then searches PATH. Set `naxus.languageServerPath` to an absolute path to override discovery. See **Output → Naxus** and run **Naxus: Restart Language Server** after updating the SDK. In restricted mode only syntax highlighting and language configuration are available.

Preview limitations include partial results for incomplete code and indirect imports. No formatter, test runner UI or debugger is included.
