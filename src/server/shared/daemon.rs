//! Serialized, bounded pool for the opt-in development SDK. Closing a
//! cancelled transport discards its entire frame, including trailing bytes.
use super::*;
use std::{
    io::{Read, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    process::Child,
    sync::Mutex,
};

struct Worker {
    child: Child,
    socket: UnixStream,
    sequence: u64,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    fn start(path: &Path, reuse: bool) -> io::Result<Self> {
        let (socket, peer) = UnixStream::pair()?;
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut cmd = command(path);
        if reuse {
            cmd.arg("--reuse");
        }
        let child = cmd
            .stdin(Stdio::from(OwnedFd::from(peer.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(peer)))
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            socket,
            sequence: 0,
        })
    }

    fn run(&mut self, args: &[&str], snapshot: &SnapshotId) -> io::Result<(bool, String)> {
        self.sequence += 1;
        let mut frame = format!(
            "NX1 {} {} {}\n",
            self.sequence,
            snapshot.version,
            args.len()
        )
        .into_bytes();
        for arg in args {
            frame.extend_from_slice(arg.as_bytes());
            frame.push(0);
        }
        self.socket.write_all(&frame)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut data = Vec::new();
        let mut chunk = [0; 8192];
        let mut end = None;
        loop {
            if snapshot.stale() || Instant::now() >= deadline {
                return Err(timed_out());
            }
            let n = match self.socket.read(&mut chunk) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            };
            if end.is_none() {
                end = chunk[..n]
                    .iter()
                    .position(|b| *b == 0)
                    .map(|i| data.len() + i);
            }
            data.extend_from_slice(&chunk[..n]);
            if data.len() > MAX_OUTPUT {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if let Some(i) = end {
                if data.last() == Some(&b'\n') {
                    let status = trailer(&data[i + 1..], self.sequence, snapshot.version)
                        .ok_or(io::ErrorKind::InvalidData)?;
                    data.truncate(i);
                    return Ok((
                        status,
                        String::from_utf8(data).map_err(|_| io::ErrorKind::InvalidData)?,
                    ));
                }
            }
        }
    }
}

fn trailer(bytes: &[u8], id: u64, version: u64) -> Option<bool> {
    let mut fields = std::str::from_utf8(bytes)
        .ok()?
        .strip_suffix('\n')?
        .split(' ');
    if fields.next()? != "NX1"
        || fields.next()?.parse::<u64>().ok()? != id
        || fields.next()?.parse::<u64>().ok()? != version
    {
        return None;
    }
    let status = fields.next()?.parse::<u8>().ok()?;
    fields.next()?.parse::<u64>().ok()?;
    fields.next()?.parse::<u64>().ok()?;
    (status <= 2 && fields.next().is_none()).then_some(status == 0)
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    root: PathBuf,
    executable: PathBuf,
    inode: u64,
    config: Option<std::time::SystemTime>,
    marker: String,
    reuse: bool,
}

#[derive(Default)]
pub(crate) struct Pool(Mutex<HashMap<Key, Worker>>);

impl Pool {
    pub(crate) fn stop(&self) {
        if let Ok(mut guard) = self.0.lock() {
            guard.clear();
        }
    }
}

pub(super) fn run(
    bin: &Path,
    file: &Path,
    mode: &str,
    cursor: usize,
    paths: &[PathBuf],
    snapshot: &SnapshotId,
) -> Option<(bool, String)> {
    let reuse = match std::env::var("NAXUS_DAEMON").ok()?.as_str() {
        "reuse" => true,
        "fresh" => false,
        _ => return None,
    };
    if bin.file_name()? != "naxus-editor" {
        return None;
    }
    let executable = bin.with_file_name("naxus-daemon");
    let marker = fs::read_to_string(bin.parent()?.parent()?.join("lib/naxus-daemon-v1")).ok()?;
    if marker.trim().len() != 64 || !marker.trim().bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let parent = file.parent()?;
    let root = parent
        .ancestors()
        .find(|p| p.join("naxus.toml").is_file())
        .unwrap_or(parent)
        .to_owned();
    let key = Key {
        config: fs::metadata(root.join("naxus.toml"))
            .and_then(|m| m.modified())
            .ok(),
        root,
        inode: fs::metadata(&executable).ok()?.ino(),
        executable,
        marker,
        reuse,
    };
    let offset = cursor.to_string();
    let mut args = vec!["editor", file.to_str()?, mode, &offset];
    for path in paths {
        args.push(path.to_str()?);
    }
    if args.len() > 4096 || args.iter().map(|s| s.len() + 1).sum::<usize>() > 1024 * 1024 {
        return None;
    }
    let mut guard = snapshot.state.workers.0.lock().ok()?;
    if snapshot.stale() {
        return None;
    }
    let pool = &mut *guard;
    pool.retain(|old, _| old.root != key.root || old == &key);
    let mut worker = match pool.remove(&key) {
        Some(w) => w,
        None => Worker::start(&key.executable, reuse).ok()?,
    };
    let result = worker.run(&args, snapshot).ok()?;
    if pool.len() >= 4 {
        pool.clear();
    }
    pool.insert(key, worker);
    Some(result)
}

#[test]
fn reject_stale_or_incompatible_response() {
    let frame = b"NX1 3 7 1 0 2\n";
    assert_eq!(trailer(frame, 3, 7), Some(false));
    assert_eq!(trailer(frame, 4, 7), None);
    assert_eq!(trailer(frame, 3, 8), None);
    assert_eq!(trailer(b"NX2 3 7 0 1 1\n", 3, 7), None);
}

#[test]
fn cancellation_and_dependency_edits_invalidate_snapshot() {
    let state = Arc::new(diagnostics::Diagnostics::default());
    let caller = Arc::new(());
    let snapshot = SnapshotId::capture(&state, &caller);
    assert!(!snapshot.stale());
    state.generation.fetch_add(1, Ordering::SeqCst);
    assert!(snapshot.stale());
    let next = SnapshotId::capture(&state, &caller);
    drop(caller);
    assert!(next.stale());
}

#[test]
fn cancelled_request_drops_the_transport() {
    // A peer that never answers must not block cancellation until the deadline.
    let caller = Arc::new(());
    let snapshot = SnapshotId::capture(&Default::default(), &caller);
    let mut worker = Worker::start(Path::new("/bin/cat"), false).unwrap();
    drop(caller);
    assert!(worker.run(&["editor"], &snapshot).is_err());
}
