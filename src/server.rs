//! Language server for Naxus. Queries use the shared compiler front end.
mod diagnostics;
mod navigation;
mod shared;
use naxus_syntax::editor::Query;
use tower_lsp::lsp_types::{
    GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverContents, HoverParams, MarkedString,
    SignatureHelp, SignatureHelpOptions, SignatureHelpParams,
};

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
    ProjectDiagnostic, analyze_project, analyze_source_text, path_to_uri, resolve_main_nx,
    uri_to_path,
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

#[derive(Clone)]
pub struct Backend {
    diagnostics: Arc<diagnostics::Diagnostics>,
    client: Client,
    workspaces: Arc<RwLock<Vec<PathBuf>>>,
    open_buffers: Arc<RwLock<HashMap<Url, String>>>,
}

impl Backend {
    fn new(client: Client) -> Self {
        Self {
            client,
            diagnostics: Default::default(),
            workspaces: Arc::new(RwLock::new(Vec::new())),
            open_buffers: Arc::new(RwLock::new(HashMap::new())),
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
                definition_provider: Some(tower_lsp::lsp_types::OneOf::Left(true)),
                hover_provider: Some(true.into()),
                signature_help_provider: Some(SignatureHelpOptions {
                    trigger_characters: Some(vec!["(".into(), ",".into()]),
                    ..Default::default()
                }),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec![
                        '"'.to_string(),
                        ".".into(),
                        ":".into(),
                        "/".into(),
                        "@".into(),
                        "'".into(),
                    ]),
                    ..Default::default()
                }),
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                ..ServerCapabilities::default()
            },
            server_info: Some(tower_lsp::lsp_types::ServerInfo {
                name: "naxus-lsp".to_string(),
                version: Some(crate::VERSION.to_string()),
            }),
            ..InitializeResult::default()
        })
    }

    async fn did_change_watched_files(
        &self,
        params: tower_lsp::lsp_types::DidChangeWatchedFilesParams,
    ) {
        if params
            .changes
            .iter()
            .any(|c| c.uri.path().ends_with("/naxus.toml") || c.uri.path().ends_with(".nx"))
        {
            self.refresh(true);
        }
    }
    async fn completion(
        &self,
        params: CompletionParams,
    ) -> tower_lsp::jsonrpc::Result<Option<CompletionResponse>> {
        let pos = params.text_document_position.position;
        Ok(self
            .query(params.text_document_position, Query::Complete)
            .await
            .and_then(|(a, items)| navigation::completion(a, items, pos)))
    }
    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> tower_lsp::jsonrpc::Result<Option<GotoDefinitionResponse>> {
        let Some((a, _)) = self
            .query(params.text_document_position_params, Query::Inspect)
            .await
        else {
            return Ok(None);
        };
        let buffers = self.open_buffers.read().await;
        let locations: Vec<_> = a
            .symbols
            .into_iter()
            .filter_map(|s| navigation::location(s, &buffers))
            .collect();
        Ok((!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations)))
    }
    async fn hover(&self, params: HoverParams) -> tower_lsp::jsonrpc::Result<Option<Hover>> {
        let Some((a, _)) = self
            .query(params.text_document_position_params, Query::Inspect)
            .await
        else {
            return Ok(None);
        };
        let values: Vec<_> = a
            .symbols
            .into_iter()
            .map(|s| MarkedString::from_language_code("naxus".into(), s.detail))
            .collect();
        Ok((!values.is_empty()).then_some(Hover {
            contents: HoverContents::Array(values),
            range: None,
        }))
    }
    async fn signature_help(
        &self,
        params: SignatureHelpParams,
    ) -> tower_lsp::jsonrpc::Result<Option<SignatureHelp>> {
        Ok(self
            .query(params.text_document_position_params, Query::Call)
            .await
            .and_then(|(a, _)| navigation::signature(a)))
    }

    async fn initialized(&self, _: tower_lsp::lsp_types::InitializedParams) {}

    async fn shutdown(&self) -> tower_lsp::jsonrpc::Result<()> {
        self.diagnostics
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(unix)]
        self.diagnostics.workers.stop();
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri;
        self.open_buffers
            .write()
            .await
            .insert(uri.clone(), params.text_document.text);
        self.refresh(false);
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;
        if let Some(change) = params.content_changes.into_iter().last() {
            self.open_buffers
                .write()
                .await
                .insert(uri.clone(), change.text);
        }
        self.refresh(true);
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        let uri = params.text_document.uri;
        if let Some(text) = params.text {
            self.open_buffers.write().await.insert(uri.clone(), text);
        }
        self.refresh(false);
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        self.open_buffers.write().await.remove(&uri);
        self.refresh(false);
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
