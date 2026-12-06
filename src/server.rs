//! LSP バックエンド（診断 MVP）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::RwLock;
use tower_lsp::lsp_types::{
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DidSaveTextDocumentParams, InitializeParams, InitializeResult, ServerCapabilities,
    TextDocumentSyncCapability, TextDocumentSyncKind, Url,
};
use tower_lsp::{Client, LanguageServer, LspService, Server};

use crate::analyze::{
    analyze_project, analyze_source_text, diag_uri_and_lsp, path_to_uri, resolve_main_nx,
    uri_to_path, ProjectDiagnostic,
};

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

        let mut diags = if let Some(main_path) = resolve_main_nx(path, &roots) {
            analyze_project(&main_path)
        } else {
            Vec::new()
        };

        let source = buffer.unwrap_or_else(|| std::fs::read_to_string(path).unwrap_or_default());
        let syntax = analyze_source_text(path, &source);
        if resolve_main_nx(path, &roots).is_some() {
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
        let mut all_uris: std::collections::HashSet<Url> =
            by_uri.keys().cloned().collect();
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
        } else if let Some(root) = params
            .root_uri
            .and_then(|u| uri_to_path(&u))
        {
            roots.push(root);
        }
        *self.workspaces.write().await = roots;

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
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