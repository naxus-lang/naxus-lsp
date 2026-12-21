//! Opt-in transport for the self-hosted compiler. Language queries and project
//! resolution run in the selected compiler, even if that process reports errors.
use super::*;
use naxus_syntax::{
    ast::SourceSpan,
    editor::{Answer, Kind, Symbol},
};
use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tower_lsp::lsp_types::Diagnostic;
type Buffers = HashMap<Url, String>;

fn bundled(executable: &Path) -> Option<PathBuf> {
    // Only the development SDK opts in. Never discover an executable by
    // walking up from an open document or from the current working directory.
    let bin = executable.parent()?;
    let marker = bin.parent()?.join("lib/naxus-editor-v1");
    marker.is_file().then(|| bin.join("naxus"))
}

pub(super) fn analyzer() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| bundled(&p))
        .or_else(|| std::env::var_os("NAXUS_ANALYZER").map(PathBuf::from))
}

struct Snapshot(PathBuf);
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Snapshot {
    fn new() -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let dir = std::env::temp_dir().join(format!(
                "naxus-lsp-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }
    fn run(
        &self,
        bin: &Path,
        file: &Path,
        buffers: &Buffers,
        mode: &str,
        cursor: usize,
    ) -> io::Result<(bool, String)> {
        if !bin.is_absolute() {
            return Err(io::Error::other("NAXUS_ANALYZER must be an absolute path"));
        }
        let output = self.0.join("output");
        let mut command = Command::new(bin);
        // The compiler locates the SDK relative to its own executable.
        command.env_remove("NAXUS_SDK");
        command
            .arg("editor")
            .arg(file)
            .arg(mode)
            .arg(cursor.to_string());
        for (i, (uri, text)) in buffers.iter().enumerate() {
            let Some(original) = uri_to_path(uri) else {
                continue;
            };
            if !original.is_file() || fs::read_to_string(&original).as_ref().ok() == Some(text) {
                continue;
            }
            let overlay = self.0.join(i.to_string());
            fs::write(&overlay, text)?;
            command.arg(original).arg(overlay);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(fs::File::create(&output)?)
            .stderr(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() > Duration::from_secs(30) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Naxus analysis timed out",
                ));
            }
            // Keep short editor queries responsive. Back off for large projects
            // so the blocking worker does not poll rapidly for the full timeout.
            let interval = if start.elapsed() < Duration::from_millis(20) {
                Duration::from_micros(500)
            } else {
                Duration::from_millis(5)
            };
            std::thread::sleep(interval);
        };
        Ok((status.success(), fs::read_to_string(output)?))
    }
}

fn source(path: &Path, buffers: &Buffers) -> Option<String> {
    if let Some(text) = buffers.get(&path_to_uri(path)?) {
        return Some(text.clone());
    }
    fs::read_to_string(path).ok()
}
fn span(text: &str, offset: usize) -> SourceSpan {
    let mut pos = SourceSpan { line: 1, column: 1 };
    for c in text.chars().take(offset) {
        if c == '\n' {
            pos.line += 1;
            pos.column = 1;
        } else {
            pos.column += 1;
        }
    }
    pos
}
pub(super) fn query(
    bin: &Path,
    file: &Path,
    buffers: &Buffers,
    cursor: usize,
    kind: Query,
) -> Option<Answer> {
    let mode = match kind {
        Query::Complete => "complete",
        Query::Inspect => "inspect",
        Query::Call => "call",
    };
    let (ok, data) = Snapshot::new()
        .ok()?
        .run(bin, file, buffers, mode, cursor)
        .ok()?;
    if !ok {
        return None;
    }
    let mut answer = Answer::default();
    let mut rows = data.lines();
    while let Some(tag) = rows.next() {
        match tag {
            "argument" => answer.argument = rows.next()?.parse().ok()?,
            "replace" => answer.replace = rows.next()?.parse().ok()?,
            "symbol" => {
                let kind = match rows.next()? {
                    "type" => Kind::Type,
                    "method" => Kind::Method,
                    "field" => Kind::Field,
                    "variable" => Kind::Variable,
                    "path" => Kind::Path,
                    "decorator" => Kind::Decorator,
                    _ => return None,
                };
                let mut symbol = Symbol::new(rows.next()?, kind, rows.next()?);
                let path = PathBuf::from(rows.next()?);
                let start = rows.next()?.parse().ok()?;
                let count: usize = rows.next()?.parse().ok()?;
                for _ in 0..count {
                    symbol.parameters.push(rows.next()?.to_owned());
                }
                if path.is_absolute()
                    && let Some(text) = source(&path, buffers)
                {
                    symbol.target = Some((path, span(&text, start)));
                }
                answer.symbols.push(symbol);
            }
            _ => return None,
        }
    }
    Some(answer)
}

fn reports(file: &Path, data: &str, buffers: &Buffers) -> Vec<ProjectDiagnostic> {
    let mut origin = file;
    let mut rows = data.lines().peekable();
    while rows.peek() == Some(&"source") {
        rows.next();
        if let Some(path) = rows.next() {
            origin = Path::new(path);
        }
    }
    let mut items = vec![];
    while let Some(first) = rows.next() {
        if first == "parse" || first == "lex" {
            let mut d = ProjectDiagnostic::opaque(origin, format!("Naxus {first} error"));
            if let Some(offset) = rows.next().and_then(|s| s.parse().ok())
                && let Some(text) = source(origin, buffers)
            {
                let pos = span(&text, offset);
                d.line = Some(pos.line);
                d.column = Some(pos.column);
            }
            items.push(d);
            break;
        }
        if Path::new(first).is_absolute()
            && let (Some(line), Some(col), Some(msg)) = (rows.next(), rows.next(), rows.next())
        {
            let mut d = ProjectDiagnostic::opaque(Path::new(first), msg.to_owned());
            d.line = line.parse().ok();
            d.column = col.parse().ok();
            items.push(d);
        } else {
            items.push(ProjectDiagnostic::opaque(file, first.to_string()));
            break;
        }
    }
    if items.is_empty() {
        items.push(ProjectDiagnostic::opaque(
            file,
            "Naxus analysis failed".into(),
        ));
    }
    items
}
pub(super) fn diagnostics(bin: &Path, buffers: &Buffers) -> HashMap<Url, Vec<Diagnostic>> {
    let mut result = HashMap::<Url, Vec<Diagnostic>>::new();
    for uri in buffers.keys() {
        let Some(file) = uri_to_path(uri) else {
            continue;
        };
        result.entry(uri.clone()).or_default();
        let issues =
            match Snapshot::new().and_then(|s| s.run(bin, &file, buffers, "diagnostics", 0)) {
                Ok((true, _)) => continue,
                Ok((false, data)) => reports(&file, &data, buffers),
                Err(e) => vec![ProjectDiagnostic::opaque(
                    &file,
                    format!("Naxus analyzer: {e}"),
                )],
            };
        for issue in issues {
            let Some(target) = path_to_uri(&issue.file) else {
                continue;
            };
            let diag = match buffers.get(&target) {
                Some(text) => crate::analyze::to_lsp_for_source(&issue, text),
                None => crate::analyze::to_lsp_diagnostic(&issue),
            };
            let out = result.entry(target).or_default();
            if !out.contains(&diag) {
                out.push(diag);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_analyzer_never_falls_back_when_the_cli_is_missing() {
        let snapshot = Snapshot::new().unwrap();
        let server = snapshot.0.join("bin/naxus-lsp");
        assert!(bundled(&server).is_none());
        fs::create_dir(snapshot.0.join("lib")).unwrap();
        fs::write(snapshot.0.join("lib/naxus-editor-v1"), "").unwrap();
        let compiler = bundled(&server).unwrap();
        assert_eq!(compiler, snapshot.0.join("bin/naxus"));
        let file = snapshot.0.join("main.nx");
        fs::write(&file, "saved").unwrap();
        let uri = path_to_uri(&file).unwrap();
        let buffers = HashMap::from([(uri.clone(), "unsaved".to_owned())]);
        let issues = diagnostics(&compiler, &buffers);
        assert!(issues[&uri][0].message.starts_with("Naxus analyzer:"));
        assert_eq!(fs::read_to_string(file).unwrap(), "saved");
    }

    #[test]
    fn syntax_error_uses_the_last_source_and_the_dirty_text() {
        let snapshot = Snapshot::new().unwrap();
        let entry = snapshot.0.join("main.nx");
        let file = snapshot.0.join("service.nx");
        let buffers = HashMap::from([(path_to_uri(&file).unwrap(), "abc\n𠮷x".into())]);
        let data = format!(
            "source\n{}\nsource\n{}\nparse\n5\n",
            entry.display(),
            file.display()
        );
        let issues = reports(&entry, &data, &buffers);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].file, file);
        assert_eq!((issues[0].line, issues[0].column), (Some(2), Some(2)));
    }
}
