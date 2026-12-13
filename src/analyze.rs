//! `naxus-syntax` から LSP 用診断を集める。

use std::path::{Path, PathBuf};
use naxus_syntax::{check, load_program, parse_source_file, resolve};
use tower_lsp::lsp_types::{
    Diagnostic, DiagnosticSeverity, Position, Range, Url,
};

const MAIN_NX: &str = "main.nx";

/// 開いているファイルの親から上に辿り、`main.nx` があるディレクトリを返す。
pub fn find_project_root(start: &Path) -> Option<PathBuf> {
    let start = start.canonicalize().ok()?;
    let mut dir = if start.is_dir() {
        start
    } else {
        start.parent()?.to_path_buf()
    };
    loop {
        if dir.join(MAIN_NX).is_file() {
            return Some(dir);
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

pub fn resolve_main_nx(path: &Path, workspaces: &[PathBuf]) -> Option<PathBuf> {
    find_project_root(path)
        .map(|r| r.join(MAIN_NX))
        .filter(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
        .or_else(|| workspaces.iter().find_map(|w| main_nx_in_workspace(w)))
}

pub fn main_nx_in_workspace(workspace: &Path) -> Option<PathBuf> {
    let main = workspace.join(MAIN_NX);
    if main.is_file() {
        main.canonicalize().ok()
    } else {
        None
    }
}

/// プロジェクト全体（`main.nx` エントリ）の診断。
pub fn analyze_project(main_nx: &Path) -> Vec<ProjectDiagnostic> {
    let mut out = Vec::new();
    let main_nx = match main_nx.canonicalize() {
        Ok(p) => p,
        Err(_) => {
            out.push(ProjectDiagnostic::opaque(
                main_nx,
                format!("main.nx を解決できません: {}", main_nx.display()),
            ));
            return out;
        }
    };

    let program = match load_program(&main_nx) {
        Ok(p) => p,
        Err(msg) => {
            out.push(parse_plain_error(&msg));
            return out;
        }
    };

    let mut di = match resolve(&program) {
        Ok(d) => d,
        Err(msg) => {
            out.push(parse_plain_error(&msg));
            return out;
        }
    };

    if let Err(d) = check(&mut di) {
        out.push(ProjectDiagnostic::from_syntax_diagnostic(
            &d,
            main_nx.parent(),
        ));
    }

    out
}

/// 単一 `.nx` の構文チェック（バッファまたは `main.nx` 未検出時）。
pub fn analyze_source_text(path: &Path, source: &str) -> Vec<ProjectDiagnostic> {
    match parse_source_file(source) {
        Ok(_) => Vec::new(),
        Err((line, msg)) => vec![ProjectDiagnostic {
            file: path.to_path_buf(),
            line: (line > 0).then_some(line as u32),
            column: None,
            message: msg.to_string(),
        }],
    }
}

#[derive(Debug, Clone)]
pub struct ProjectDiagnostic {
    pub file: PathBuf,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: String,
}

impl ProjectDiagnostic {
    fn opaque(path: &Path, message: String) -> Self {
        Self {
            file: path.to_path_buf(),
            line: None,
            column: None,
            message,
        }
    }

    fn from_syntax_diagnostic(
        d: &naxus_syntax::Diagnostic,
        fallback_dir: Option<&Path>,
    ) -> Self {
        let file = d
            .file
            .clone()
            .or_else(|| fallback_dir.map(|dir| dir.join(MAIN_NX)))
            .unwrap_or_else(|| PathBuf::from(MAIN_NX));
        Self {
            file,
            line: d.line,
            column: d.column,
            message: d.message.clone(),
        }
    }
}

fn parse_plain_error(msg: &str) -> ProjectDiagnostic {
    if let Some(parsed) = parse_path_line_message(msg) {
        return parsed;
    }
    ProjectDiagnostic {
        file: PathBuf::from(MAIN_NX),
        line: None,
        column: None,
        message: msg.to_string(),
    }
}

/// `…/foo.nx:line: メッセージ` または `…/foo.nx: メッセージ`
fn parse_path_line_message(msg: &str) -> Option<ProjectDiagnostic> {
    let anchor = ".nx:";
    let pos = msg.find(anchor)?;
    let path = PathBuf::from(msg[..pos + 3].trim());
    let mut rest = msg[pos + 4..].trim();
    if let Some(stripped) = rest.strip_prefix(':') {
        rest = stripped.trim();
    }
    if let Some((line_str, message)) = rest.split_once(':') {
        if let Ok(line) = line_str.trim().parse::<u32>() {
            return Some(ProjectDiagnostic {
                file: path,
                line: Some(line),
                column: None,
                message: message.trim().to_string(),
            });
        }
    }
    Some(ProjectDiagnostic {
        file: path,
        line: None,
        column: None,
        message: rest.to_string(),
    })
}

pub fn to_lsp_diagnostic(d: &ProjectDiagnostic) -> Diagnostic {
    Diagnostic {
        range: project_range(d),
        severity: Some(DiagnosticSeverity::ERROR),
        code: None,
        code_description: None,
        source: Some("naxus".to_string()),
        message: d.message.clone(),
        related_information: None,
        tags: None,
        data: None,
    }
}

fn project_range(d: &ProjectDiagnostic) -> Range {
    let line = d.line.unwrap_or(1).saturating_sub(1);
    let col = d.column.unwrap_or(1).saturating_sub(1);
    Range {
        start: Position { line, character: col },
        end: Position {
            line,
            character: col.saturating_add(1),
        },
    }
}

pub fn path_to_uri(path: &Path) -> Option<Url> {
    Url::from_file_path(path).ok()
}

pub fn uri_to_path(uri: &Url) -> Option<PathBuf> {
    uri.to_file_path().ok()
}

pub fn diag_uri_and_lsp(d: &ProjectDiagnostic) -> Option<(Url, Diagnostic)> {
    let uri = path_to_uri(&d.file)?;
    Some((uri, to_lsp_diagnostic(d)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_load_style_error() {
        let msg = "/tmp/main.nx:4: 式を書いてください";
        let d = parse_path_line_message(msg).expect("parse");
        assert_eq!(d.line, Some(4));
        assert!(d.message.contains("式"));
    }

    #[test]
    fn find_examples_main() {
        assert_example_project_clean("examples/main.nx");
    }

    #[test]
    fn find_examples_struct() {
        assert_example_project_clean("examples/struct/main.nx");
    }

    #[test]
    fn find_examples_map() {
        assert_example_project_clean("examples/map/main.nx");
    }

    #[test]
    fn find_examples_kv() {
        assert_example_project_clean("examples/kv/main.nx");
    }

    #[test]
    fn find_examples_http() {
        assert_example_project_clean("examples/http/main.nx");
    }

    #[test]
    fn find_examples_pg() {
        assert_example_project_clean("examples/pg/main.nx");
    }

    #[test]
    fn find_examples_pg_http() {
        assert_example_project_clean("examples/pg-http/main.nx");
    }

    #[test]
    fn find_examples_json_list() {
        assert_example_project_clean("examples/json-list/main.nx");
    }

    #[test]
    fn find_examples_projection() {
        assert_example_project_clean("examples/projection/main.nx");
    }

    #[test]
    fn find_examples_object() {
        assert_example_project_clean("examples/object/main.nx");
    }

    #[test]
    fn find_examples_generics() {
        assert_example_project_clean("examples/generics/main.nx");
    }

    #[test]
    fn find_examples_tuple() {
        assert_example_project_clean("examples/tuple/main.nx");
    }

    #[test]
    fn find_examples_generic_factory() {
        assert_example_project_clean("examples/generic-factory/main.nx");
    }

    #[test]
    fn find_examples_di_scopes() {
        assert_example_project_clean("examples/di-scopes/main.nx");
    }

    #[test]
    fn syntax_parse_error_in_buffer() {
        let path = PathBuf::from("/tmp/bad-syntax.nx");
        let src = "class App { run() { return +; } }\n";
        let diags = analyze_source_text(&path, src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(diags[0].message.contains("式"), "{}", diags[0].message);
    }

    fn assert_example_project_clean(rel: &str) {
        let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../naxus-compiler/")
            .join(rel);
        if !entry.is_file() {
            return;
        }
        let root = find_project_root(&entry).expect("project root");
        assert!(root.join(MAIN_NX).is_file());
        let diags = analyze_project(&root.join(MAIN_NX));
        assert!(diags.is_empty(), "{rel}: {diags:?}");
    }
}