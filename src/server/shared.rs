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

#[cfg(unix)]
pub(super) mod daemon;

// The revision covers all open buffers, including dirty dependencies.
// Dropping the async caller cancels the blocking request.
pub(super) struct SnapshotId {
    state: Arc<diagnostics::Diagnostics>,
    version: u64,
    caller: std::sync::Weak<()>,
}

impl SnapshotId {
    pub(super) fn capture(state: &Arc<diagnostics::Diagnostics>, caller: &Arc<()>) -> Self {
        Self {
            state: state.clone(),
            version: state.generation.load(Ordering::SeqCst),
            caller: Arc::downgrade(caller),
        }
    }

    pub(super) fn stale(&self) -> bool {
        self.caller.upgrade().is_none()
            || self.version != self.state.generation.load(Ordering::SeqCst)
    }
}

fn command(bin: &Path) -> Command {
    let mut command = Command::new(bin);
    // Editor requests use an absolute executable and resolve packages in
    // its own SDK. Keep the workspace's build settings out of the child.
    command.env_clear();
    for key in [
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "SystemRoot",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

fn bundled(executable: &Path) -> Option<PathBuf> {
    // Only the development SDK opts in. Never discover an executable by
    // walking up from an open document or from the current working directory.
    let bin = executable.parent()?;
    let lib = bin.parent()?.join("lib");
    if lib.join("naxus-editor-v2").is_file() {
        return Some(bin.join("naxus-editor"));
    }
    lib.join("naxus-editor-v1")
        .is_file()
        .then(|| bin.join("naxus"))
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
}

// No temporary directory is needed for saved files. Build one overlay set
// per diagnostic pass, keeping it alive until all requests finish.
#[derive(Default)]
struct Overlays {
    dir: Option<Snapshot>,
    paths: Vec<PathBuf>,
}

impl Overlays {
    fn prepare(buffers: &Buffers) -> io::Result<Self> {
        let mut result = Self::default();
        for (i, (uri, text)) in buffers.iter().enumerate() {
            let Some(original) = uri_to_path(uri) else {
                continue;
            };
            if !original.is_file() || fs::read(&original).as_deref().ok() == Some(text.as_bytes()) {
                continue;
            }
            if result.dir.is_none() {
                result.dir = Some(Snapshot::new()?);
            }
            let overlay = result.dir.as_ref().unwrap().0.join(i.to_string());
            fs::write(&overlay, text)?;
            result.paths.extend([original, overlay]);
        }
        Ok(result)
    }

    fn run(
        &self,
        bin: &Path,
        file: &Path,
        mode: &str,
        cursor: usize,
        snapshot: &SnapshotId,
    ) -> io::Result<(bool, String)> {
        if !bin.is_absolute() {
            return Err(io::Error::other("NAXUS_ANALYZER must be an absolute path"));
        }
        #[cfg(unix)]
        if let Some(result) = daemon::run(bin, file, mode, cursor, &self.paths, snapshot) {
            return Ok(result);
        }
        if snapshot.stale() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        #[cfg(unix)]
        let (reader, writer) = std::os::unix::net::UnixStream::pair()?;
        #[cfg(unix)]
        let output = Stdio::from(std::os::fd::OwnedFd::from(writer));
        #[cfg(not(unix))]
        let output = Stdio::piped();
        let mut command = command(bin);
        let mut child = command
            .arg("editor")
            .arg(file)
            .arg(mode)
            .arg(cursor.to_string())
            .args(&self.paths)
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(Stdio::null())
            .spawn()?;
        // Command retains its copy of the socket until dropped. EOF must
        // depend only on the writer in the child.
        drop(command);
        let deadline = Instant::now() + Duration::from_secs(30);
        #[cfg(unix)]
        let data = read_output(reader, deadline);
        #[cfg(not(unix))]
        let data = read_output(&mut child, deadline);
        let result = data.and_then(|data| finish(&mut child, deadline, data));
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }
}

// Drain stdout as the child writes it. Waiting for the process first could
// deadlock on a large completion list. One deadline covers EOF and exit.
const MAX_OUTPUT: usize = 16 * 1024 * 1024;

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Naxus analysis timed out")
}

#[cfg(unix)]
fn read_output(
    mut reader: std::os::unix::net::UnixStream,
    deadline: Instant,
) -> io::Result<String> {
    use std::io::Read;
    let mut data = Vec::new();
    let mut block = [0; 8192];
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(timed_out)?;
        if left.is_zero() {
            return Err(timed_out());
        }
        if let Err(error) = reader.set_read_timeout(Some(left)) {
            // On Darwin the peer can close between reads. SO_RCVTIMEO then
            // returns EINVAL even with unread data. Drain through EOF without
            // risking an unbounded read if the error had another cause.
            if error.kind() != io::ErrorKind::InvalidInput {
                return Err(error);
            }
            reader.set_nonblocking(true)?;
        }
        match reader.read(&mut block) {
            Ok(0) => break,
            Ok(n) if n + data.len() <= MAX_OUTPUT => data.extend_from_slice(&block[..n]),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversize analyzer output",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(timed_out()),
            Err(e) => return Err(e),
        }
    }
    String::from_utf8(data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(not(unix))]
fn read_output(child: &mut std::process::Child, deadline: Instant) -> io::Result<String> {
    use std::io::Read;
    use std::sync::mpsc;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing analyzer output"))?;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new().spawn(move || {
        let mut data = String::new();
        let result = stdout.take(MAX_OUTPUT as u64 + 1).read_to_string(&mut data);
        let _ = tx.send(result.map(|_| data));
    })?;

    let data = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => timed_out(),
            _ => io::Error::other("analyzer output disconnected"),
        })??;
    if data.len() > MAX_OUTPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversize analyzer output",
        ));
    }
    Ok(data)
}

fn finish(
    child: &mut std::process::Child,
    deadline: Instant,
    data: String,
) -> io::Result<(bool, String)> {
    let mut spins = 0;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status.success(), data));
        }
        if Instant::now() >= deadline {
            return Err(timed_out());
        }
        if spins < 4 {
            spins += 1;
            std::thread::yield_now();
        } else {
            std::thread::sleep(Duration::from_micros(250));
        }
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
    snapshot: &SnapshotId,
) -> Option<Answer> {
    let mode = match kind {
        Query::Complete => "complete",
        Query::Inspect => "inspect",
        Query::Call => "call",
    };
    let (ok, data) = Overlays::prepare(buffers)
        .ok()?
        .run(bin, file, mode, cursor, snapshot)
        .ok()?;
    if !ok || snapshot.stale() {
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
pub(super) fn diagnostics(
    bin: &Path,
    buffers: &Buffers,
    snapshot: &SnapshotId,
) -> HashMap<Url, Vec<Diagnostic>> {
    let mut result = HashMap::<Url, Vec<Diagnostic>>::new();
    let overlays = Overlays::prepare(buffers);
    for uri in buffers.keys() {
        let Some(file) = uri_to_path(uri) else {
            continue;
        };
        result.entry(uri.clone()).or_default();
        let issues = match overlays
            .as_ref()
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
            .and_then(|s| s.run(bin, &file, "diagnostics", 0, snapshot))
        {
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

    #[cfg(unix)]
    #[test]
    fn analyzer_output_survives_peer_close_before_read() {
        use std::io::Write;
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let response = "symbol\nmethod\nequal\n";
        writer.write_all(response.as_bytes()).unwrap();
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(read_output(reader, deadline).unwrap(), response);
    }

    #[test]
    fn dedicated_editor_takes_precedence_even_when_missing() {
        let snapshot = Snapshot::new().unwrap();
        let server = snapshot.0.join("bin/naxus-lsp");
        let lib = snapshot.0.join("lib");
        fs::create_dir(&lib).unwrap();
        fs::write(lib.join("naxus-editor-v1"), "").unwrap();
        fs::write(lib.join("naxus-editor-v2"), "").unwrap();
        assert_eq!(
            bundled(&server),
            Some(server.with_file_name("naxus-editor"))
        );
    }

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
        let caller = Arc::new(());
        let snapshot = SnapshotId::capture(&Default::default(), &caller);
        let issues = diagnostics(&compiler, &buffers, &snapshot);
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
