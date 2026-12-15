use std::collections::BTreeSet;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use latchd::client::{Client, ClientError};
use latchd::paths::{self, KernelRecord};
use latchd::protocol::{Exit, Request, State};

use super::{files, inventory::Inventory};
use crate::session::paths::SessionId;

const TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Session {
    pub id: String,
    pub running: bool,
    dir: PathBuf,
    socket: Option<(PathBuf, Metadata, Metadata)>,
    client: Option<Client>,
}

pub(super) fn discover(root: &Path, inventory: &Inventory) -> Result<Vec<Session>> {
    let uid = unsafe { libc::getuid() };
    let base = std::env::var_os("LATCHD_SOCKET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/latchd-{uid}")));
    let physical_base = platform_path(&base);
    let base_meta = files::metadata(&physical_base)?;
    if let Some(meta) = &base_meta {
        if !files::same(meta, &files::directory(&physical_base)?.metadata()?)
            || !files::owned(meta, true)
        {
            bail!("the latchd socket directory is ambiguous");
        }
    }

    let mut sessions = Vec::new();
    let mut known_sockets = BTreeSet::new();
    if let Some(expected) = inventory.file(&root.join("sessions")) {
        let session_dir = root.join("sessions");
        if !files::same(expected, &files::directory(&session_dir)?.metadata()?) {
            bail!("the sessions directory changed");
        }
        let mut entries = fs::read_dir(&session_dir)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|name| SessionId::parse(name).is_ok()) else {
                continue;
            };
            let dir = entry.path();
            let expected = inventory
                .file(&dir)
                .context("a session directory is ambiguous")?;
            if !files::same(expected, &files::directory(&dir)?.metadata()?) {
                bail!("session {id} changed during inventory");
            }
            let literal = paths::socket_path_at(&base, root, id)?;
            let socket = physical_base.join(literal.file_name().unwrap());
            known_sockets.insert(socket.clone());
            let record_path = dir.join(paths::KERNEL_RECORD);
            let record: Option<KernelRecord> = inventory
                .file(&record_path)
                .map(|meta| read_json(&record_path, meta))
                .transpose()?;
            if let Some(record) = &record {
                if record.kernel != paths::KERNEL_NAME
                    || record.pid <= 1
                    || platform_path(&record.socket) != socket
                {
                    bail!("session {id} has an unfamiliar socket or kernel record; use its original socket directory");
                }
            }
            let mut session = Session {
                id: id.to_owned(),
                running: false,
                dir,
                socket: None,
                client: None,
            };
            if let Some(socket_meta) = files::metadata(&socket)? {
                let record = record.context("a session socket has no validated kernel record")?;
                if !socket_meta.file_type().is_socket() || !files::owned(&socket_meta, true) {
                    bail!("session {id} has an unsafe socket");
                }
                let parent = base_meta
                    .clone()
                    .context("the socket directory appeared during inventory")?;
                match Client::connect_with_timeout(&socket, TIMEOUT) {
                    Ok(mut client) => {
                        let stat = client.stat()?;
                        if stat.id != id
                            || stat.protocol != latchd::protocol::PROTOCOL_VERSION
                            || stat.daemon_pid != record.pid
                            || client.peer_pid()? != record.pid
                        {
                            bail!("session {id} responded with an unexpected kernel identity");
                        }
                        session.running = stat.state == State::Running;
                        session.client = Some(client);
                    }
                    Err(ClientError::Connect(error))
                        if error.kind() == io::ErrorKind::ConnectionRefused =>
                    {
                        session.require_exit(inventory)?;
                    }
                    Err(error) => {
                        return Err(error).with_context(|| format!("cannot verify session {id}"))
                    }
                }
                session.socket = Some((socket, socket_meta, parent));
            } else {
                session.require_exit(inventory)?;
            }
            sessions.push(session);
        }
    }

    if base_meta.is_some() {
        let sample = paths::socket_path_at(&physical_base, root, "ses_probe")?;
        let prefix = sample
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix("ses_probe.sock"))
            .unwrap();
        for entry in fs::read_dir(&physical_base)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".sock"))
                && !known_sockets.contains(&entry.path())
            {
                bail!(
                    "a socket matching this home has no session record; inspect {}",
                    entry.path().display()
                );
            }
        }
    }
    Ok(sessions)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path, meta: &Metadata) -> Result<T> {
    Ok(serde_json::from_slice(&files::read(path, meta, 8192)?)?)
}

impl Session {
    fn require_exit(&self, inventory: &Inventory) -> Result<()> {
        let path = self.dir.join(paths::EXIT_RECORD);
        let meta = inventory
            .file(&path)
            .with_context(|| format!("session {} has no verified exit", self.id))?;
        let _: Exit = read_json(&path, meta)
            .with_context(|| format!("session {} has no valid exit record", self.id))?;
        Ok(())
    }

    pub fn close(mut self, stop_sessions: bool) -> Result<()> {
        if let Some(mut client) = self.client.take() {
            if client.stat()?.state == State::Running {
                if !stop_sessions {
                    bail!("session {} is running", self.id);
                }
                // Signal through the verified connection. latchd signals its
                // own child under its session lock, without PID lookup here.
                if let Err(error) = client.call(&Request::Signal {
                    signal: libc::SIGTERM,
                }) {
                    if client.stat()?.state != State::Exited {
                        return Err(error.into());
                    }
                }
                let deadline = Instant::now() + TIMEOUT;
                while client.stat()?.state == State::Running && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(25));
                }
                if client.stat()?.state == State::Running {
                    bail!(
                        "session {} ignored SIGTERM; stop it manually and retry",
                        self.id
                    );
                }
            }
            client.call(&Request::Kill)?;
        }
        if let Some((socket, meta, parent)) = self.socket {
            let deadline = Instant::now() + Duration::from_secs(4);
            while files::metadata(&socket)?.is_some() && Instant::now() < deadline {
                // A stale socket has no server to unlink it.
                if matches!(Client::connect_with_timeout(&socket, TIMEOUT), Err(ClientError::Connect(error)) if error.kind() == io::ErrorKind::ConnectionRefused)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if files::metadata(&socket)?.is_some() {
                match Client::connect_with_timeout(&socket, TIMEOUT) {
                    Err(ClientError::Connect(error))
                        if error.kind() == io::ErrorKind::ConnectionRefused =>
                    {
                        files::remove(&socket, &meta, &parent)?;
                    }
                    Err(ClientError::Connect(error)) if error.kind() == io::ErrorKind::NotFound => {
                    }
                    _ => bail!(
                        "session {} still owns a socket or its identity changed",
                        self.id
                    ),
                }
            }
        }
        Ok(())
    }
}

fn platform_path(path: &Path) -> PathBuf {
    // macOS ships these system aliases. No user-controlled symlink is followed.
    #[cfg(target_os = "macos")]
    for alias in ["/tmp", "/var"] {
        if let Ok(suffix) = path.strip_prefix(alias) {
            return Path::new("/private")
                .join(alias.trim_start_matches('/'))
                .join(suffix);
        }
    }
    path.to_owned()
}
