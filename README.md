# naxus-lsp

[Report an issue / 不具合・改善の報告](https://github.com/naxus-lang/naxus-docs/issues) · 公開できる最小例と対象リポジトリを記載してください。

Naxus 用の言語サーバーと VS Code・Cursor 用の拡張です。言語の解析は [naxus-compiler](https://github.com/naxus-lang/naxus-compiler) と同じ `naxus-syntax` を使用します。

## VS Code / Cursor で使う

1. Apple Silicon Mac で [SDK の導入手順](https://github.com/naxus-lang/naxus-compiler/blob/main/README.ja.md) に従い、mise で SDK を導入します。初回のバイナリ公開まではローカル配布試験用です。
2. プロジェクトで `mise which naxus` と `mise which naxus-lsp` を実行し、同じ SDK の bin 以下を指していることを確認します。
3. 拡張機能の「VSIX からインストール…」で同じリリースの `naxus-0.1.0.vsix` を選びます。信頼できるプロジェクトをフォルダーで開き、`.nx` を開きます。制限モードでは言語サーバーを起動しません。

拡張は `naxus.languageServerPath` の絶対パスを優先し、未設定時はフォルダーごとに `mise which naxus` の隣の `naxus-lsp` を使います。mise で CLI が見つからない場合は PATH を検索します。SDK を更新したら「Naxus: Restart Language Server」を実行してください。起動先は「出力」の Naxus で確認できます。

### M25.8 の開発 SDK

開発 SDK の `lib/naxus-editor-v2` を検出した場合、既定では要求ごとに同じ SDK の `bin/naxus-editor` を起動します。通常 CLI の `naxus editor` と同じ Naxus コードでプロジェクトを読み、診断と問い合わせに応答します。旧開発 SDK の `lib/naxus-editor-v1` では引き続き `bin/naxus` を使います。公開 SDK の既定は Rust 版です。

macOS の開発 SDK で `lib/naxus-daemon-v1` がある場合、LSP 起動時に `NAXUS_DAEMON=fresh` で常駐のみ、`NAXUS_DAEMON=reuse` で字句・構文解析結果の再利用も試せます。プロジェクト単位で最大 4 子プロセスを保持し、要求を直列化します。未保存の依存先を含む編集世代が進むと古い結果を破棄します。通信に失敗すると同じ SDK の単発版で再試行し、次の要求で子を起動し直します。

単体のサーバーでは `NAXUS_ANALYZER` でどちらの実行ファイルも指定できます。

```sh
mise run build
NAXUS_ANALYZER="$sdk/bin/naxus-editor" python3 -B scripts/test-lsp.py target/debug/naxus-lsp "$sdk"
NAXUS_ANALYZER="$sdk/bin/naxus" python3 -B scripts/test-lsp.py target/debug/naxus-lsp "$sdk"
```

開発 SDK では同梱版を優先します。解析に失敗した場合、別の解析器に切り替えません。
環境変数は `PATH`、`HOME`、`TMPDIR`、`LANG`、`LC_ALL`、`LC_CTYPE`、`SystemRoot` のうち設定済みのものを渡します。パッケージの参照先は解析器自身の SDK から決まります。
編集中の内容は権限を制限した一時ディレクトリへ保存し、元のパスと組にしてコンパイラへ渡します。
解析器が扱う Unicode スカラー位置と LSP の UTF-16 位置はサーバーで変換します。
未保存の依存先を含む定義移動、入力途中の補完、ホバー、引数ヒント、診断を
[標準入出力試験](scripts/test-lsp.py)で確認できます。詳細は
[共通解析の検証](https://github.com/naxus-lang/naxus-docs/blob/main/compiler/self-hosting.md)を参照してください。

### M25.4 の対応範囲

- 定義へ移動（F12）、ホバー、ドット補完、メソッドの引数ヒントに対応しています。対象は直接 import した型、DI で受け取った依存先、メソッド、フィールド、引数、ローカル変数です。
- 相対パス、`[paths]`、`@naxus/` の補完と、テスト種別に応じた `@naxus/test` の候補を表示します。
- 開いているプロジェクトとテストの診断をまとめて更新します。編集中は構文、保存後はプロジェクトの意味解析まで検査します。
- 未完成のコードや間接参照では候補が不足する場合があります。自動 import、整形、リネーム、参照検索、テスト実行ボタン、デバッガーは対象外です。

## 既存の補完と診断

M24 の構成とスコープの診断には共有の naxus-syntax を使用します。`Http.` と `Sse.`、型を明示した HttpServer・HttpOptions・HttpsOptions・HttpRequest・WebSocketConnection・WebSocketBinary のメンバー、`providers: [` に続く設定関数を補完します。補完候補の自動 import は行いません。

M23・M23.5 の Subject、Observable、Subscription を型候補に追加しました。ローカル変数に対する subscribe、mergeMap、switchMap、debounce、throttle、toAsyncStream、nextFrom、unsubscribe などの補完と、購読専用の値への発行や移動済みハンドルの診断に共有の naxus-syntax を使用します。

M22 の `Task.` に対して all、spawn、run、yield を補完し、型位置では Future と Task を提示します。関数型、クロージャ、分割代入、未 await や二重取得の診断は共有の naxus-syntax が担当します。組み込み Tuple は廃止しました。

M21 の Thread、Parallel、MemoryOrder、Thread.scope の引数、new で作成した Atomic、Mutex、Channel、ThreadPool のメソッド候補を共有パーサから取得します。借用とメモリ順序の誤りは共有の意味解析で診断します。

診断に加え、`offsetOf<Row>("…")` の引用符内では保存済みプロジェクトのフィールドを補完します。具体化したジェネリック struct にも対応します。

`Ref<T>`、`MutRef<T>`、`Ptr<T>` の型候補と、型付きの参照引数や単純なローカル参照に対するドット入力時のフィールド補完に対応します。候補は共有パーサと保存済みの型宣言から取得します。`view` の宣言を色分けし、型付き引数と `new` で構築したローカルのフィールドを補完します。最後の使用までの借用競合と、参照返却・view の保持に関する診断にはコンパイラの意味解析を使います。

`Arena.` と `Pool.` の with、同期ブロックの引数に対する確保・操作メソッドを補完します。領域の所有値の移動、借用中の reserve、Pool の要素制限は共有の naxus-syntax で検査します。

`extern "C"` の宣言、@BorrowedFrom、@CountedBy、NULL 判定と借用競合を共有の naxus-syntax で検査します。型注釈のコロンに続けて NativeHandle、CInt、CUInt、CSize、CStr、CBytes、CStrArray の候補を表示します。C ヘッダとの照合は行いません。

`Fields.` と `Field.` で構造体の展開に使う候補を表示します。投影した行型と NativeHandle のメソッド引数の借用は共有の意味解析で検査します。

## 開発用ビルド

`naxus-compiler` と `naxus-lsp` を同じ親ディレクトリに clone し、`naxus-lsp` で実行します。

```sh
mise trust   # 初回
mise install
mise run build
```

バイナリ: `target/debug/naxus-lsp`（stdio で LSP）。

## CI

[GitHub Actions](https://github.com/naxus-lang/naxus-lsp/actions/workflows/ci.yml) はブランチへの push、プルリクエスト、手動実行で起動します。

- macOS と Linux で `mise.toml` 指定の Rust を使い、ビルド、単体テスト、stdio 結合試験、共有解析器のエディタ機能のテストを実行します。
- VS Code 拡張は Linux と Node.js 24 で `npm ci`、`npm run package` を実行し、VSIX の同梱ファイルとライセンス、起動ファイルと文法を確認します。

CI でも `naxus-lsp` と `naxus-compiler` を同じ親ディレクトリに配置します。共有の解析器やテスト用サンプルを更新するときは、先にコンパイラの変更を push し、[ci.yml](.github/workflows/ci.yml) の `naxus-lang/naxus-compiler` の `ref` を対応するコミット ID に更新してください。

## プロジェクトモデル

- コンパイラと同様、**`main.nx` をエントリ**に `load_program` → `resolve` → `check` する。
- CLI と同じ `naxus-syntax` で最寄りの `naxus.toml` を読み、`entry`、`src/main.nx` と `main.nx` の自動検出、`[paths]` を解決する。設定がない場合は従来どおり親方向に `main.nx` を探す。
- `src/**/*.test.nx` と `spec/**/*.spec.nx` は保存したファイルごとにテスト用 DI グラフと型を診断する。VS Code 拡張は `naxus.toml` の変更も監視する。
- **編集中のファイル**はバッファから構文チェック。意味解析・import は **保存済みディスク**（他ファイルの未保存変更は反映されない）。

## VSIX の作成と検証

Node.js 24 と Python 3 を使います。配布物に Node.js やネイティブバイナリは含めません。

```sh
cd editors/vscode
npm ci --ignore-scripts --no-audit --no-fund
npm run package
cd ../..
python3 -B scripts/check-vsix.py
python3 -B scripts/test-lsp.py target/debug/naxus-lsp ../naxus-compiler
```

macOS では VS Code と Cursor のアプリ本体に対しても試験できます。次のコマンドは一時ディレクトリに mise の SDK と VSIX を導入し、エディタごとに独立したプロファイルを使います。末尾に `code` または `cursor` を指定すると片方だけを実行できます。

```sh
python3 -B scripts/test-editor.py ../naxus-compiler/out/dist/naxus-0.1.0-preview.1-macos-arm64.tar.gz editors/vscode/naxus-0.1.0.vsix
```

## 関連

| リポジトリ | 役割 |
|-----------|------|
| [naxus-docs](https://github.com/naxus-lang/naxus-docs) | ADR・GLOSSARY |
| [naxus-compiler](https://github.com/naxus-lang/naxus-compiler) | コンパイラ + `naxus-syntax` |
