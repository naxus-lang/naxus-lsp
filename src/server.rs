//! LSP 診断と 参照・offsetOf の補完。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::RwLock;
use tower_lsp::lsp_types::{
    CompletionItem, CompletionItemKind, CompletionOptions, CompletionParams, CompletionResponse,
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DidSaveTextDocumentParams, InitializeParams, InitializeResult, Position, ServerCapabilities,
    TextDocumentSyncCapability, TextDocumentSyncKind, Url,
};
use tower_lsp::{Client, LanguageServer, LspService, Server};

use crate::analyze::{
    ProjectDiagnostic, analyze_project, analyze_source_text, diag_uri_and_lsp, path_to_uri,
    resolve_main_nx, uri_to_path,
};

fn source_completions(
    main: &std::path::Path,
    text: &str,
    cursor: Position,
) -> Option<Vec<CompletionItem>> {
    let line_start = text
        .split_inclusive('\n')
        .take(cursor.line as usize)
        .map(str::len)
        .sum::<usize>();
    let line = text.lines().nth(cursor.line as usize)?;
    let prefix = String::from_utf16(
        &line
            .encode_utf16()
            .take(cursor.character as usize)
            .collect::<Vec<_>>(),
    )
    .ok()?;
    let head = text.get(..line_start + prefix.len())?;
    if let Some(methods) = naxus_syntax::parser::Parser::memory_completion(head) {
        return Some(
            methods
                .iter()
                .map(|name| CompletionItem {
                    label: (*name).into(),
                    kind: Some(CompletionItemKind::METHOD),
                    ..Default::default()
                })
                .collect(),
        );
    }
    if head.trim_end().ends_with("providers: [") {
        return Some(
            ["provideHttp", "providePostgres"]
                .into_iter()
                .map(|name| CompletionItem {
                    label: name.into(),
                    kind: Some(CompletionItemKind::FUNCTION),
                    ..Default::default()
                })
                .collect(),
        );
    }
    if head.trim_end().ends_with(':') {
        return Some(
            [
                "HttpRequest",
                "HttpResponse",
                "HttpOptions",
                "HttpsOptions",
                "HttpServer",
                "WebSocketConnection",
                "WebSocketBinary",
                "Future",
                "AsyncStream",
                "Subject",
                "Observable",
                "Subscription",
                "AbortSignal",
                "AbortController",
                "Task",
                "Ref",
                "MutRef",
                "Ptr",
                "NativeHandle",
                "CInt",
                "CUInt",
                "CSize",
                "CStr",
                "CBytes",
                "CStrArray",
            ]
            .into_iter()
            .map(|name| CompletionItem {
                label: name.into(),
                kind: Some(CompletionItemKind::CLASS),
                ..Default::default()
            })
            .collect(),
        );
    }
    let query = naxus_syntax::parser::Parser::offset_completion(head)
        .or_else(|| naxus_syntax::parser::Parser::reference_completion(head))?;
    let program = naxus_syntax::load_program(main).ok()?;
    let di = naxus_syntax::resolve(&program).ok()?;
    Some(
        naxus_syntax::layout::complete_fields(&di, &query)
            .into_iter()
            .map(|label| CompletionItem {
                label,
                kind: Some(CompletionItemKind::FIELD),
                ..Default::default()
            })
            .collect(),
    )
}

pub struct Backend {
    client: Client,
    workspaces: Arc<RwLock<Vec<PathBuf>>>,
    open_buffers: Arc<RwLock<HashMap<Url, String>>>,
}

impl Backend {
    fn new(client: Client) -> Self {
        Self {
            client,
            workspaces: Arc::new(RwLock::new(Vec::new())),
            open_buffers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn refresh_diagnostics(&self, uri: &Url) {
        let path = match uri_to_path(uri) {
            Some(p) => p,
            None => return,
        };
        if path.ends_with("naxus.toml") {
            let mut diagnostics = vec![];
            let open: Vec<_> = self
                .open_buffers
                .read()
                .await
                .keys()
                .filter_map(uri_to_path)
                .filter(|p| p.extension().is_some_and(|e| e == "nx"))
                .collect();
            for file in open {
                diagnostics.extend(self.collect_diagnostics(&file).await)
            }
            self.publish_grouped(diagnostics).await;
            return;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("nx") {
            return;
        }

        let diags = self.collect_diagnostics(&path).await;
        self.publish_grouped(diags).await;
    }

    async fn collect_diagnostics(&self, path: &PathBuf) -> Vec<ProjectDiagnostic> {
        let roots = self.workspaces.read().await.clone();
        let buffer = {
            let uri = path_to_uri(path);
            let guard = self.open_buffers.read().await;
            uri.and_then(|u| guard.get(&u).cloned())
        };

        if !naxus_syntax::manifest::test_path(path)
            && let Some(dir) = path.parent()
        {
            let result = naxus_syntax::manifest::Project::discover(dir)
                .and_then(|p| p.map(|p| p.main()).transpose());
            if let Err(e) = result {
                return vec![ProjectDiagnostic::opaque(path, e)];
            }
        }
        if naxus_syntax::manifest::test_path(path) {
            if let Some(text) = &buffer
                && std::fs::read_to_string(path).as_ref().ok() != Some(text)
            {
                return analyze_source_text(path, text);
            }
            return crate::analyze::analyze_suite(path);
        }
        let mut diags = if let Some(main_path) = resolve_main_nx(path, &roots) {
            analyze_project(&main_path)
        } else {
            Vec::new()
        };

        let source = buffer.unwrap_or_else(|| std::fs::read_to_string(path).unwrap_or_default());
        let syntax = analyze_source_text(path, &source);
        if resolve_main_nx(path, &roots).is_some() {
            // Saved diagnostics already include this file's semantic checks.
            if std::fs::read_to_string(path).is_ok_and(|disk| disk == source) {
                return diags;
            }
            diags.retain(|d| d.file != *path);
            diags.extend(syntax);
        } else if diags.is_empty() {
            diags = syntax;
        }

        diags
    }

    async fn publish_grouped(&self, diags: Vec<ProjectDiagnostic>) {
        let mut by_uri: HashMap<Url, Vec<tower_lsp::lsp_types::Diagnostic>> = HashMap::new();
        for d in &diags {
            if let Some((uri, lsp)) = diag_uri_and_lsp(d) {
                by_uri.entry(uri).or_default().push(lsp);
            }
        }

        let buffers = self.open_buffers.read().await;
        let mut all_uris: std::collections::HashSet<Url> = by_uri.keys().cloned().collect();
        all_uris.extend(buffers.keys().cloned());

        for uri in all_uris {
            let list = by_uri.get(&uri).cloned().unwrap_or_default();
            self.client
                .publish_diagnostics(uri.clone(), list, None)
                .await;
        }
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(
        &self,
        params: InitializeParams,
    ) -> tower_lsp::jsonrpc::Result<InitializeResult> {
        let mut roots = Vec::new();
        if let Some(folders) = params.workspace_folders {
            for f in folders {
                if let Some(p) = uri_to_path(&f.uri) {
                    roots.push(p);
                }
            }
        } else if let Some(root) = params.root_uri.and_then(|u| uri_to_path(&u)) {
            roots.push(root);
        }
        *self.workspaces.write().await = roots;

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec!['"'.to_string(), ".".into(), ":".into()]),
                    ..Default::default()
                }),
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                ..ServerCapabilities::default()
            },
            server_info: Some(tower_lsp::lsp_types::ServerInfo {
                name: "naxus-lsp".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
            ..InitializeResult::default()
        })
    }

    async fn did_change_watched_files(
        &self,
        params: tower_lsp::lsp_types::DidChangeWatchedFilesParams,
    ) {
        if let Some(event) = params
            .changes
            .into_iter()
            .find(|change| change.uri.path().ends_with("/naxus.toml"))
        {
            self.refresh_diagnostics(&event.uri).await;
        }
    }

    async fn completion(
        &self,
        params: CompletionParams,
    ) -> tower_lsp::jsonrpc::Result<Option<CompletionResponse>> {
        let pos = params.text_document_position;
        let uri = pos.text_document.uri;
        let Some(path) = uri_to_path(&uri) else {
            return Ok(None);
        };
        let Some(main) = resolve_main_nx(&path, &self.workspaces.read().await[..]) else {
            return Ok(None);
        };
        let Some(text) = self.open_buffers.read().await.get(&uri).cloned() else {
            return Ok(None);
        };
        Ok(source_completions(&main, &text, pos.position).map(CompletionResponse::Array))
    }

    async fn initialized(&self, _: tower_lsp::lsp_types::InitializedParams) {}

    async fn shutdown(&self) -> tower_lsp::jsonrpc::Result<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri;
        self.open_buffers
            .write()
            .await
            .insert(uri.clone(), params.text_document.text);
        self.refresh_diagnostics(&uri).await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;
        if let Some(change) = params.content_changes.into_iter().last() {
            self.open_buffers
                .write()
                .await
                .insert(uri.clone(), change.text);
        }
        self.refresh_diagnostics(&uri).await;
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        let uri = params.text_document.uri;
        if let Some(text) = params.text {
            self.open_buffers.write().await.insert(uri.clone(), text);
        }
        self.refresh_diagnostics(&uri).await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        self.open_buffers.write().await.remove(&uri);
        self.client
            .publish_diagnostics(uri.clone(), vec![], None)
            .await;
    }
}

pub async fn run() {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    let (service, socket) = LspService::new(|client| Backend::new(client));
    Server::new(stdin, stdout, socket).serve(service).await;
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn web_projects() {
        for example in ["web", "web-pg"] {
            let main = PathBuf::from(format!("../naxus-compiler/examples/{example}/main.nx"));
            for d in analyze_project(&main) {
                assert_ne!(
                    d.severity,
                    tower_lsp::lsp_types::DiagnosticSeverity::ERROR,
                    "{}",
                    d.message
                );
            }
        }
    }
    #[test]
    fn concurrency_completions() {
        let main = PathBuf::from("../naxus-compiler/examples/threads/main.nx");
        for (suffix, expected) in [
            (
                "private config: HttpOptions) {} run() { this.config.",
                "bind",
            ),
            (
                "private secure: HttpsOptions) {} run() { this.secure.",
                "tls",
            ),
            ("value: WebSocketBinary) { value.", "bytes"),
            ("socket: WebSocketConnection) { socket.", "binaryMessages"),
            ("socket: WebSocketConnection) { socket.", "sendBytes"),
            ("Http.", "ok"),
            ("Sse.", "event"),
            ("providers: [", "provideHttp"),
            ("providers: [", "providePostgres"),
            ("socket: WebSocketConnection) { socket.", "messages"),
            (
                "private server: HttpServer) {} run() { this.server.",
                "listen",
            ),
            ("req: HttpRequest) { req.", "signal"),
            ("Task.", "yield"),
            ("Task.", "sleep"),
            ("Task.", "race"),
            ("Task.", "allSettled"),
            ("Task.", "readLinesAsync"),
            ("Task.", "listenAsync"),
            ("Task.", "connectTlsAsync"),
            ("Task.", "acceptTlsAsync"),
            ("Task.", "readBytesAsync"),
            ("Task.", "closeSocket"),
            ("Thread.", "scope"),
            ("MemoryOrder.", "Acquire"),
            ("Parallel.", "invoke"),
            ("Thread.scope(s => { s.", "spawnOwned"),
            ("let s = new Subject<int>(); s.", "subscribe"),
            ("let o: Observable<int> = s; o.", "mergeMap"),
            (
                "let sub = s.subscribe(x => console.log(x)); sub.",
                "unsubscribe",
            ),
            ("let s = new Subject<int>(); s.", "nextFrom"),
            ("let o: Observable<int> = s; o.", "switchMap"),
            ("let o: Observable<int> = s; o.", "debounce"),
            ("let o: Observable<int> = s; o.", "toAsyncStream"),
            ("Observable.", "combineLatest"),
            (
                "let sub = s.subscribeAsync(x => this.save(x)); sub.",
                "join",
            ),
            (
                "let sub: Subscription = s.subscribe(x => this.f(x)); sub.",
                "unsubscribeAsync",
            ),
            ("Overflow.", "DropOldest"),
            ("let q = new Channel<int>(2); q.", "receive"),
            ("let a = new Atomic<int>(1); a.", "compareExchange"),
            ("let m = new Mutex<int>(1); m.", "withLock"),
            ("let p = new ThreadPool(2); p.", "sum"),
        ] {
            let text = format!("class App {{ run() {{ {suffix}");
            let items =
                source_completions(&main, &text, Position::new(0, text.len() as u32)).unwrap();
            assert!(items.iter().any(|i| i.label == expected), "{suffix}");
        }
    }

    #[test]
    fn memory_fields() {
        let main = PathBuf::from("../naxus-compiler/examples/allocators/main.nx");
        for (text, methods) in [
            (
                "class App { run() { Arena.with(a => { a.",
                vec!["list", "map", "object", "withFrame"],
            ),
            (
                "class App { run() { Pool.with<Row>(2, p => { p.",
                vec!["insert", "get", "has", "remove"],
            ),
        ] {
            let found =
                source_completions(&main, text, Position::new(0, text.len() as u32)).unwrap();
            assert_eq!(
                found.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
                methods
            );
        }
        assert!(
            naxus_syntax::parser::Parser::memory_completion("Arena.with(a => {}); a.").is_none()
        );
    }

    #[test]
    fn view_fields() {
        let main = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../naxus-compiler/examples/views/main.nx");
        let text = "class App { f(v: PositionView) { v.";
        let items = source_completions(&main, text, Position::new(0, text.len() as u32)).unwrap();
        assert_eq!(
            items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
            ["point", "title", "data", "count"]
        );
    }
    #[test]
    fn reference_fields() {
        let main = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../naxus-compiler/examples/references/main.nx");
        for text in [
            "class App { f(p: Ref<Position>) { p.",
            "class App { f(p: MutRef<Position>) { p.",
            "class App { f(xs: List<Position>) { let p = &xs[0]; p.",
        ] {
            let items =
                source_completions(&main, text, Position::new(0, text.len() as u32)).unwrap();
            assert_eq!(
                items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
                ["x", "y"]
            );
        }
    }
    #[test]
    fn record_expansion_completions() {
        for (text, expected) in [("Fields.", "map"), ("Field.", "index")] {
            let items =
                source_completions(&PathBuf::new(), text, Position::new(0, text.len() as u32))
                    .unwrap();
            assert!(items.iter().any(|item| item.label == expected));
        }
    }

    #[test]
    fn offset_completion_uses_shared_fields_and_utf16() {
        let main = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../naxus-compiler/examples/layout/main.nx");
        for (ty, expected) in [
            ("Row", vec!["id", "position", "active"]),
            ("Box<Vector>", vec!["item", "id"]),
        ] {
            let text = format!("console.log(\"𐐀\", offsetOf<{ty}>(\"");
            let items = source_completions(
                &main,
                &text,
                Position::new(0, text.encode_utf16().count() as u32),
            )
            .unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.label.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}
