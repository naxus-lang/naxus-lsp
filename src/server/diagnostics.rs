//! Reconcile the complete set of open projects and suites. A partial result
//! must never clear diagnostics owned by another entry point.
use super::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tower_lsp::lsp_types::Diagnostic;

type Results = HashMap<Url, Vec<Diagnostic>>;

#[derive(Default)]
pub(super) struct Diagnostics {
    pub(super) generation: AtomicU64,
    #[cfg(unix)]
    pub(super) workers: shared::daemon::Pool,
    published: tokio::sync::Mutex<Results>,
}
fn collect(
    buffers: &HashMap<Url, String>,
    roots: &[PathBuf],
    snapshot: &shared::SnapshotId,
) -> Results {
    if let Some(bin) = shared::analyzer() {
        return shared::diagnostics(&bin, buffers, snapshot);
    }
    let mut mains = HashSet::new();
    let mut reports = vec![];
    let mut overlays = HashMap::new();
    let mut result = Results::new();
    for (uri, source) in buffers {
        let Some(path) = uri_to_path(uri) else {
            continue;
        };
        result.entry(uri.clone()).or_default();
        let dirty = std::fs::read_to_string(&path).as_ref().ok() != Some(source);
        if dirty {
            overlays.insert(path.clone(), analyze_source_text(&path, source));
        }
        if naxus_syntax::manifest::test_path(&path) {
            if !dirty {
                reports.extend(crate::analyze::analyze_suite(&path))
            }
            continue;
        }
        let project = path
            .parent()
            .map_or(Ok(None), naxus_syntax::manifest::Project::discover)
            .and_then(|p| p.map(|p| p.main()).transpose());
        match project {
            Err(e) => reports.push(ProjectDiagnostic::opaque(&path, e)),
            Ok(main) => match main.or_else(|| resolve_main_nx(&path, roots)) {
                Some(main) => {
                    mains.insert(main);
                }
                None if !dirty => reports.extend(analyze_source_text(&path, source)),
                _ => {}
            },
        }
    }
    for main in mains {
        reports.extend(analyze_project(&main))
    }
    reports.retain(|d| !overlays.contains_key(&d.file));
    for d in reports.into_iter().chain(overlays.into_values().flatten()) {
        if let Some(uri) = path_to_uri(&d.file) {
            let diag = match buffers.get(&uri) {
                Some(source) => crate::analyze::to_lsp_for_source(&d, source),
                None => crate::analyze::to_lsp_diagnostic(&d),
            };
            let values = result.entry(uri).or_default();
            if !values.contains(&diag) {
                values.push(diag)
            }
        }
    }
    result
}

impl Backend {
    pub(super) fn refresh(&self, typing: bool) {
        let server = self.clone();
        let generation = self.diagnostics.generation.fetch_add(1, Ordering::SeqCst) + 1;
        tokio::spawn(async move {
            if typing {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            let stale = || generation != server.diagnostics.generation.load(Ordering::SeqCst);
            if stale() {
                return;
            }
            // Serialize snapshots, not notifications. Parsing never holds a buffer lock.
            let mut previous = server.diagnostics.published.lock().await;
            if stale() {
                return;
            }
            let caller = Arc::new(());
            let snapshot = shared::SnapshotId::capture(&server.diagnostics, &caller);
            let buffers = server.open_buffers.read().await.clone();
            let roots = server.workspaces.read().await.clone();
            let Ok(current) =
                tokio::task::spawn_blocking(move || collect(&buffers, &roots, &snapshot)).await
            else {
                return;
            };
            if stale() {
                return;
            }
            for (uri, diags) in &current {
                if previous.get(uri) != Some(diags) {
                    server
                        .client
                        .publish_diagnostics(uri.clone(), diags.clone(), None)
                        .await;
                }
            }
            for uri in previous.keys().filter(|u| !current.contains_key(*u)) {
                server
                    .client
                    .publish_diagnostics(uri.clone(), vec![], None)
                    .await;
            }
            *previous = current;
        });
    }
}
