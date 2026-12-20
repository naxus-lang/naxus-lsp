//! `naxus-syntax` から LSP 用診断を集める。

use naxus_syntax::parser::Parser;
use std::path::{Path, PathBuf};
use tower_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, Position, Range, Url};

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
    if let Some(dir) = path.parent()
        && let Ok(Some(p)) = naxus_syntax::manifest::Project::discover(dir)
    {
        return p.main().ok();
    }
    find_project_root(path)
        .map(|r| r.join(MAIN_NX))
        .filter(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
        .or_else(|| workspaces.iter().find_map(|w| main_nx_in_workspace(w)))
}

pub fn main_nx_in_workspace(workspace: &Path) -> Option<PathBuf> {
    if let Ok(Some(p)) = naxus_syntax::manifest::Project::discover(workspace) {
        return p.main().ok();
    }
    let main = workspace.join(MAIN_NX);
    if main.is_file() {
        main.canonicalize().ok()
    } else {
        None
    }
}

pub fn analyze_suite(path: &Path) -> Vec<ProjectDiagnostic> {
    let mut diagnostics = vec![];
    let result = (|| {
        let dir = path.parent().ok_or("テストのパスが不正です")?;
        let project = naxus_syntax::manifest::Project::discover(dir)?
            .ok_or("テストには naxus.toml が必要です")?;
        naxus_syntax::testing::Suite::read(&project, path)?.program()
    })()
    .map_err(naxus_syntax::Diagnostic::from_loader)
    .and_then(|program| {
        naxus_syntax::diagnostic::analyze_program(program, |d| diagnostics.push(d.clone()), |_| {})
    });
    if let Err(error) = result {
        diagnostics.push(error)
    }
    diagnostics
        .iter()
        .map(|d| {
            let mut diag = ProjectDiagnostic::from_syntax_diagnostic(d, path.parent());
            if d.file.is_none() {
                diag.file = path.to_owned()
            }
            diag
        })
        .collect()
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

    let result = naxus_syntax::diagnostic::analyze_file(&main_nx, |d| {
        out.push(ProjectDiagnostic::from_syntax_diagnostic(
            d,
            main_nx.parent(),
        ));
    });
    if let Err(d) = result {
        out.push(ProjectDiagnostic::from_syntax_diagnostic(
            &d,
            main_nx.parent(),
        ));
    }

    out
}

/// 単一 `.nx` の構文チェック（バッファまたは `main.nx` 未検出時）。
pub fn analyze_source_text(path: &Path, source: &str) -> Vec<ProjectDiagnostic> {
    match Parser::new(source).and_then(|mut parser| parser.parse_source_file()) {
        Ok(_) => Vec::new(),
        Err(error) => vec![ProjectDiagnostic {
            file: path.to_path_buf(),
            severity: DiagnosticSeverity::ERROR,
            line: Some(error.line as u32),
            column: Some(error.column as u32),
            message: error.message.to_owned(),
        }],
    }
}

#[derive(Debug, Clone)]
pub struct ProjectDiagnostic {
    pub file: PathBuf,
    pub severity: DiagnosticSeverity,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: String,
}

impl ProjectDiagnostic {
    pub(crate) fn opaque(path: &Path, message: String) -> Self {
        Self {
            file: path.to_path_buf(),
            severity: DiagnosticSeverity::ERROR,
            line: None,
            column: None,
            message,
        }
    }

    fn from_syntax_diagnostic(d: &naxus_syntax::Diagnostic, fallback_dir: Option<&Path>) -> Self {
        let file = d
            .file
            .clone()
            .or_else(|| fallback_dir.map(|dir| dir.join(MAIN_NX)))
            .unwrap_or_else(|| PathBuf::from(MAIN_NX));
        Self {
            file,
            severity: match d.severity {
                naxus_syntax::DiagnosticSeverity::Warning => DiagnosticSeverity::WARNING,
                naxus_syntax::DiagnosticSeverity::Error => DiagnosticSeverity::ERROR,
            },
            line: d.line,
            column: d.column,
            message: d.message.clone(),
        }
    }
}

pub fn to_lsp_diagnostic(d: &ProjectDiagnostic) -> Diagnostic {
    let source = std::fs::read_to_string(&d.file).unwrap_or_default();
    to_lsp_for_source(d, &source)
}

pub(crate) fn to_lsp_for_source(d: &ProjectDiagnostic, source: &str) -> Diagnostic {
    Diagnostic {
        range: project_range(d, source),
        severity: Some(d.severity),
        code: None,
        code_description: None,
        source: Some("naxus".to_string()),
        message: d.message.clone(),
        related_information: None,
        tags: None,
        data: None,
    }
}

fn project_range(d: &ProjectDiagnostic, text: &str) -> Range {
    let line = d.line.unwrap_or(1).saturating_sub(1);
    let scalar = d.column.unwrap_or(1).saturating_sub(1) as usize;
    let source = text.lines().nth(line as usize).unwrap_or("");
    let col = source
        .chars()
        .take(scalar)
        .map(char::len_utf16)
        .sum::<usize>() as u32;
    let width = source.chars().nth(scalar).map_or(1, char::len_utf16) as u32;
    Range {
        start: Position {
            line,
            character: col,
        },
        end: Position {
            line,
            character: col + width,
        },
    }
}

pub fn path_to_uri(path: &Path) -> Option<Url> {
    Url::from_file_path(path).ok()
}

pub fn uri_to_path(uri: &Url) -> Option<PathBuf> {
    uri.to_file_path().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_aliases_and_suites_share_diagnostics() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("nx-lsp-toml-{}", std::process::id()));
        fs::create_dir_all(root.join("src")).unwrap();
        let root = root.canonicalize().unwrap();
        let src = root.join("src");
        let main = src.join("main.nx");
        let test = src.join("store.test.nx");
        let manifest = root.join("naxus.toml");
        let config = "name='app'\nversion='1'\n[paths]\n'@app'='src'\n";
        fs::write(&manifest, config).unwrap();
        fs::write(&main, "class App { run() { return 0.0; } }").unwrap();
        fs::write(
            src.join("store.nx"),
            "class Store { private n: int; get(): int {return this.n;} }",
        )
        .unwrap();
        let source = "import { Test, Expect } from '@naxus/test';\nimport { Store } from '@app/store';\nclass StoreTest {constructor(private store: Store) {}\n@Test() gets() {Expect.equal(this.store.get(), 0);} }";
        fs::write(&test, source).unwrap();
        assert_eq!(main_nx_in_workspace(&root), Some(main.clone()));
        assert_eq!(resolve_main_nx(&test, &[]), Some(main));
        let ok = analyze_suite(&test);
        assert!(ok.is_empty(), "{ok:?}");
        fs::write(&test, source.replace("store.get()", "store.n")).unwrap();
        let private = analyze_suite(&test);
        assert!(
            private
                .iter()
                .any(|d| d.file == test && d.line == Some(4) && d.message.contains("Store.n")),
            "{private:?}"
        );
        fs::write(&test, source).unwrap();
        fs::write(&manifest, config.replace("'src'", "'.'")).unwrap();
        let missing = analyze_suite(&test);
        assert!(
            missing.iter().any(|d| d.file == test
                && d.line == Some(2)
                && d.column.is_some()
                && d.message.contains("@app/store")),
            "{missing:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unsaved_syntax_error_uses_the_buffer_for_utf16_offsets() {
        let source = "class App {\n  run() { let label = \"𠮷\"; let x = ; return 0.0; }\n}\n";
        let reports = analyze_source_text(Path::new("unsaved/main.nx"), source);
        assert_eq!(reports.len(), 1);
        let diag = to_lsp_for_source(&reports[0], source);
        assert_eq!(diag.range.start, Position::new(1, 36));
        assert_eq!(diag.range.end, Position::new(1, 37));
    }

    #[test]
    fn parse_load_style_error() {
        let msg = "/tmp/main.nx:4: 式を書いてください";
        let d = naxus_syntax::Diagnostic::from_loader(msg.into());
        assert_eq!(d.line, Some(4));
        assert!(d.message.contains("式"));
    }

    #[test]
    fn imported_diagnostics_use_utf16_and_keep_warning_severity() {
        let root = std::env::temp_dir().join(format!("nx-lsp-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        let service = root.join("service.nx");
        std::fs::write(&main,"import { Service } from './service.nx'; class App { constructor(private s: Service) {} run(){return 0.0;} }").unwrap();
        let prefix = r#"class Service { test(): void { console.log("日本語😀"); "#;
        std::fs::write(&service, format!(r#"{prefix}let x: int = "error"; }} }}"#)).unwrap();
        let result = analyze_project(&main);
        assert_eq!(result.len(), 1, "{result:?}");
        assert_eq!(result[0].file, service.canonicalize().unwrap());
        let diag = to_lsp_diagnostic(&result[0]);
        assert_eq!(
            diag.range.start.character,
            prefix.encode_utf16().count() as u32
        );
        assert_eq!(diag.severity, Some(DiagnosticSeverity::ERROR));
        std::fs::write(root.join("tag.nx"), "@decorator() class Tag {}").unwrap();
        std::fs::write(
            &service,
            "import { Tag } from './tag.nx'; @Tag() class Service {}",
        )
        .unwrap();
        let result = analyze_project(&main);
        assert_eq!(result.len(), 1);
        assert_eq!(
            to_lsp_diagnostic(&result[0]).severity,
            Some(DiagnosticSeverity::WARNING)
        );
        std::fs::remove_dir_all(root).unwrap();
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
    fn find_examples_async() {
        assert_example_project_clean("examples/async/main.nx");
        assert_example_project_clean("examples/async-state/main.nx");
        assert_example_project_clean("examples/async-clock/main.nx");
        assert_example_project_clean("examples/async-events/main.nx");
    }

    #[test]
    fn find_examples_destructure() {
        assert_example_project_clean("examples/destructure/main.nx");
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
    fn string_methods_use_utf16_diagnostic_columns() {
        assert_example_project_clean("examples/strings/main.nx");
        let root = std::env::temp_dir().join(format!("nx-lsp-strings-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        let prefix = r#"    let value = "記事𠮷"."#;
        for (call, reason) in [
            ("substring(0, 4)", "範囲外"),
            ("scalarIndex(true)", "int"),
            ("indexOf(0)", "string"),
        ] {
            std::fs::write(
                &main,
                format!("class App {{ run() {{\n{prefix}{call};\nreturn 0.0; }} }}"),
            )
            .unwrap();
            let diags = analyze_project(&main);
            assert_eq!(diags.len(), 1, "{diags:?}");
            let d = to_lsp_diagnostic(&diags[0]);
            assert!(d.message.contains(reason), "{d:?}");
            assert_eq!(d.range.start.line, 1);
            assert_eq!(
                d.range.start.character as usize,
                prefix.encode_utf16().count(),
                "{d:?}"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn enum_patterns_use_the_shared_checker_and_utf16_offsets() {
        assert_example_project_clean("examples/enums/main.nx");
        let root = std::env::temp_dir().join(format!("nx-lsp-enums-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        std::fs::write(root.join("mode.nx"), "enum Mode { All; Title(string); }").unwrap();
        let prefix = r#"    let note = "記事𠮷"; "#;
        for (stmt, mark, reason) in [
            ("match (Mode.All) { .All => {} }", "match", ".Title"),
            (
                "match (Mode.All) { .Title(s) => {} .Title(_) => {} }",
                "Title(_)",
                "重複",
            ),
            ("match (Mode.All) { .Unknown => {} }", "Unknown", "未知"),
            ("let x = Mode.Title(42);", "Title", "string"),
        ] {
            let line = format!("{prefix}{stmt}");
            std::fs::write(&main,format!("import {{ Mode }} from './mode.nx';\nclass App {{ run() {{\n{line}\nreturn 0.0; }} }}")).unwrap();
            let diags = analyze_project(&main);
            assert_eq!(diags.len(), 1, "{diags:?}");
            let d = to_lsp_diagnostic(&diags[0]);
            assert!(d.message.contains(reason), "{d:?}");
            assert_eq!(d.range.start.line, 2);
            assert_eq!(
                d.range.start.character as usize,
                line[..line.find(mark).unwrap()].encode_utf16().count(),
                "{d:?}"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn generic_methods_report_the_call_or_the_specific_body_error() {
        assert_example_project_clean("examples/generic-methods/main.nx");
        let root = std::env::temp_dir().join(format!("nx-lsp-generics-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        for (call, reason) in [
            ("same(u8(1), 2)", "u8 と int"),
            ("same<int,int>(1, 2)", "型引数は 1 個"),
            ("empty()", "型引数を明示"),
            ("add(true)", "呼び出し元"),
        ] {
            std::fs::write(
                &main,
                format!(
                    "class App {{
  same<T>(x:T, y:T):T {{return x;}}
  empty<T>():List<T> {{return new List<T> {{}};}}
  add<T>(x:T):T {{return x+x;}}
  run() {{
    let result = this.{call};
    return 0.0;
  }}
}}"
                ),
            )
            .unwrap();
            let diags = analyze_project(&main);
            assert_eq!(diags.len(), 1, "{diags:?}");
            let d = to_lsp_diagnostic(&diags[0]);
            assert!(d.message.contains(reason), "{d:?}");
            if call == "add(true)" {
                assert_eq!(d.range.start.line, 3, "{d:?}");
                assert!(d.message.contains("main.nx:6:23"), "{d:?}");
            } else {
                assert_eq!(
                    (d.range.start.line, d.range.start.character),
                    (5, 22),
                    "{d:?}"
                );
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn array_examples_and_borrow_diagnostics() {
        assert_example_project_clean("examples/arrays/main.nx");
        let root = std::env::temp_dir().join(format!("nx-lsp-arrays-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        for (stmt, expected) in [
            ("let b: Array<int, 2> = a;", "一致しません"),
            ("let b = [1, true];", "同じ型"),
            ("let b = a[1];", "範囲外"),
            (
                "let b = a.slice(0, 1); a[0] = 2; console.log(b[0]);",
                "借用中",
            ),
        ] {
            std::fs::write(
                &main,
                format!("class App {{ run() {{ let a = [1];\n{stmt}\nreturn 0.0; }} }}"),
            )
            .unwrap();
            let diags = analyze_project(&main);
            assert_eq!(diags.len(), 1, "{diags:?}");
            let d = to_lsp_diagnostic(&diags[0]);
            assert_eq!(d.range.start.line, 1, "{d:?}");
            assert!(d.message.contains(expected), "{d:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn explicit_loans_use_shared_diagnostics() {
        assert_example_project_clean("examples/references/main.nx");
        assert_example_project_clean("examples/views/main.nx");
        assert_example_project_clean("examples/allocators/main.nx");
        let root = std::env::temp_dir().join(format!("nx-lsp-ref-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        std::fs::write(
            &main,
            "class App { run() {\nlet x=1; let r=&x;\nlet w=&mut x; console.log(*r); return 0.0; } }",
        )
        .unwrap();
        let diagnostics = analyze_project(&main);
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            diagnostics.iter().any(|d| d.line == Some(3)
                && d.message.contains("競合")
                && d.message.contains("2:")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn native_handles_use_shared_ownership_diagnostics() {
        for example in [
            "io",
            "io/fallback",
            "io/pcm",
            "compiler-mini/file",
            "cqrs-strict/export",
        ] {
            assert_example_project_clean(&format!("examples/{example}/main.nx"));
        }
        let root = std::env::temp_dir().join(format!("nx-lsp-io-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        let ffi = root.join("test-ffi.nx");
        let holder = root.join("pair.nx");
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../naxus-compiler/scripts/io");
        let decl = std::fs::read_to_string(fixture.join("test-ffi.nx"))
            .unwrap()
            .replace("@naxus/io/native-resource", "./native-resource.nx");
        std::fs::copy(
            fixture.join("../../packages/@naxus/io/native-resource.nx"),
            root.join("native-resource.nx"),
        )
        .unwrap();
        let object = std::fs::read_to_string(fixture.join("pair.nx")).unwrap();
        let app = "import { Pair } from './pair.nx'; import { test_new } from './test-ffi.nx';
class App { run() { let a = new Pair { first: test_new(1), last: test_new(2) };
let b = a; console.log(b.id()); return 0.0; } }";
        std::fs::write(&main, app).unwrap();
        std::fs::write(&ffi, &decl).unwrap();
        std::fs::write(&holder, &object).unwrap();
        assert!(analyze_project(&main).is_empty());
        for (path, before, after, message) in [
            (&main, "b.id()", "a.id()", "移動済み"),
            (
                &holder,
                "test_id(this.first)",
                "other_id(this.first)",
                "NativeHandle<Other>",
            ),
            (
                &holder,
                "return test_id",
                "test_drop(this.first); return test_id",
                "直接呼び出せません",
            ),
            (
                &ffi,
                "test_drop(probe: NativeHandle<Probe>",
                "test_drop(probe: native",
                "解放関数",
            ),
        ] {
            let original = std::fs::read_to_string(path).unwrap();
            std::fs::write(path, original.replace(before, after)).unwrap();
            let diagnostics = analyze_project(&main);
            assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
            assert!(diagnostics[0].message.contains(message), "{diagnostics:?}");
            assert_eq!(diagnostics[0].file, path.canonicalize().unwrap());
            std::fs::write(path, original).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn c_abi_examples_and_borrow_diagnostics() {
        assert_example_project_clean("examples/ffi/main.nx");
        assert_example_project_clean("scripts/ffi/main.nx");
        let root = std::env::temp_dir().join(format!("nx-lsp-cabi-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        std::fs::write(
            root.join("probe-ffi.nx"),
            r#"extern "C" function probe(n:CInt):void;"#,
        )
        .unwrap();
        std::fs::write(
            &main,
            "import { probe } from './probe-ffi.nx'; class App { run(){probe(1);return 0.0;} }",
        )
        .unwrap();
        let errors = analyze_project(&main);
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("i32") && e.file == main.canonicalize().unwrap()),
            "{errors:?}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn decimal_example_checks_rounding_and_typed_errors() {
        assert_example_project_clean("examples/decimal/main.nx");
    }

    #[test]
    fn numeric_example_uses_shared_width_and_shift_semantics() {
        assert_example_project_clean("examples/numeric/main.nx");
    }

    #[test]
    fn compiler_mini_uses_shared_return_and_string_semantics() {
        assert_example_project_clean("examples/compiler-mini/main.nx");
    }

    #[test]
    fn cqrs_examples_use_shared_semantics() {
        for example in ["cqrs-basic", "cqrs", "cqrs-strict", "cqrs-strict/http"] {
            assert_example_project_clean(&format!("examples/{example}/main.nx"));
        }
    }

    #[test]
    fn class_dependency_error_points_to_imported_constructor() {
        let root = std::env::temp_dir().join(format!("nx-lsp-di-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        let service = root.join("service.nx");
        std::fs::write(&main, "import { Service } from './service.nx'; class App { constructor(private service: Service) {} run(){ return 0.0; } }").unwrap();
        std::fs::write(
            root.join("guard.nx"),
            "@decorator() class Guard { compose(t: ClassRef) { t.allowDependencies(); } }",
        )
        .unwrap();
        std::fs::write(root.join("store.nx"), "class Store {}").unwrap();
        std::fs::write(
            &service,
            "import { Guard } from './guard.nx'; import { Store } from './store.nx';
@Guard() class Service {
 constructor(private store: Store) {}
}",
        )
        .unwrap();
        let result = analyze_project(&main);
        assert_eq!(result.len(), 1, "{result:?}");
        assert_eq!(result[0].file, service.canonicalize().unwrap());
        let diag = to_lsp_diagnostic(&result[0]);
        assert_eq!(diag.range.start.line, 2);
        assert_eq!(diag.severity, Some(DiagnosticSeverity::ERROR));
        assert!(diag.message.contains("App → Service → Store"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn observable_is_read_only() {
        let root = std::env::temp_dir().join(format!("nx-lsp-reactive-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.nx");
        let src = "class App {run(){let s=new Subject<int>();let o:Observable<int> = s;o.next(1);return 0.0;}}";
        std::fs::write(&path, src).unwrap();
        let errors = analyze_project(&path);
        assert!(
            errors.iter().any(|d| d.message.contains("購読専用")),
            "{errors:?}"
        );
    }

    #[test]
    fn syntax_parse_error_in_buffer() {
        let path = PathBuf::from("/tmp/bad-syntax.nx");
        let src = "class App { run() { return +; } }\n";
        let diags = analyze_source_text(&path, src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(diags[0].message.contains("式"), "{}", diags[0].message);
    }

    #[test]
    fn effect_diagnostics_follow_di_calls() {
        let root = std::env::temp_dir().join(format!("nx-lsp-effects-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.nx");
        std::fs::write(root.join("no-heap.nx"),r#"@decorator() class NoHeap { describe(){ return new EffectRole { forbid: "heap" }; } }"#).unwrap();
        std::fs::write(
            root.join("worker.nx"),
            "class Worker { work(){ let values = new List<int> {}; return 1.0; } }",
        )
        .unwrap();
        std::fs::write(&main,"import { NoHeap } from './no-heap.nx';\nimport { Worker } from './worker.nx';\nclass App { constructor(private worker: Worker) {}\n@NoHeap() run() { return this.worker.work(); } }").unwrap();
        let errors = analyze_project(&main);
        assert_eq!(errors.len(), 1, "{errors:?}");
        let d = to_lsp_diagnostic(&errors[0]);
        assert!(
            d.message.contains("App.run → Worker.work") && d.message.contains("@NoHeap"),
            "{d:?}"
        );
        assert_eq!(d.range.start.line, 3);
    }

    fn assert_example_project_clean(rel: &str) {
        let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../naxus-compiler/")
            .join(rel);
        assert!(
            entry.is_file(),
            "missing compiler fixture: {}",
            entry.display()
        );
        let root = find_project_root(&entry).expect("project root");
        assert!(root.join(MAIN_NX).is_file());
        let diags = analyze_project(&root.join(MAIN_NX));
        assert!(diags.is_empty(), "{rel}: {diags:?}");
    }
}

#[test]
fn nullable_assignment_uses_shared_diagnostic() {
    // Also allow a sibling Alpha checkout with the earlier tests/ layout.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../naxus-compiler");
    let specs = if root.join("rust-compiler/tests").is_dir() {
        "rust-compiler/tests"
    } else if root.join("spec").is_dir() {
        "spec"
    } else {
        "tests"
    };
    let main = root
        .join(specs)
        .join("fixtures/nullable-assignment/main.nx");
    let diagnostics = analyze_project(&main);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(
        diagnostics[0]
            .message
            .contains("nullable 変数への再代入には未対応です")
    );
    assert_eq!(diagnostics[0].file, main.canonicalize().unwrap());
}
