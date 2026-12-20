//! Headless sibling of the hosted TUI. A channel client owns the root turn.
//! Forward WebSocket bytes without decoding, storing or replaying decisions.
use super::*;
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::SocketAddr;

fn forward(mut client: UnixStream, upstream: &Path) -> Result<()> {
    // Darwin accepts sockets with the listener's nonblocking flag. The
    // bidirectional copies must wait for the next frame, even after long idle.
    client.set_nonblocking(false)?;
    latchd::peer::require_same_user(&client)?;
    let mut server = UnixStream::connect(fs::canonicalize(upstream)?)?;
    latchd::peer::require_same_user(&server)?;
    let mut reader = server.try_clone()?;
    let mut writer = client.try_clone()?;
    thread::Builder::new().spawn(move || {
        let _ = std::io::copy(&mut reader, &mut writer);
        let _ = writer.shutdown(Shutdown::Both);
    })?;
    let _ = std::io::copy(&mut client, &mut server);
    let _ = server.shutdown(Shutdown::Both);
    Ok(())
}

/// Run one private channel host until its server exits or the group stops.
pub fn run(program: &str, path: &Path) -> Result<()> {
    // Codex can shorten its upstream socket with a symlink. The client
    // connects directly to the relay address, which must fit as supplied.
    let address = SocketAddr::from_pathname(path)
        .context("Invalid Codex host socket address. Use a shorter absolute socket path.")?;
    let dir = fs::symlink_metadata(path.parent().context("missing socket directory")?)?;
    anyhow::ensure!(
        dir.is_dir() && dir.uid() == unsafe { libc::geteuid() } && dir.mode() & 0o077 == 0,
        "expected private socket directory"
    );
    anyhow::ensure!(
        queue::codex_version(program).is_some_and(|v| queue::qualified_version(&v)),
        "unqualified Codex version"
    );
    let upstream = path.with_extension("upstream");
    let mut server = ManagedChild(
        Command::new(program)
            .args(["app-server", "--listen"])
            .arg(format!("unix://{}", upstream.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while !upstream.exists() {
        anyhow::ensure!(
            server.0.try_wait()?.is_none() && Instant::now() < deadline,
            "private server unavailable"
        );
        thread::sleep(CHILD_POLL_INTERVAL);
    }
    let listener = UnixListener::bind_addr(&address)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    while server.0.try_wait()?.is_none() {
        match listener.accept() {
            Ok((stream, _)) => {
                let target = upstream.clone();
                thread::Builder::new().spawn(move || {
                    let _ = forward(stream, &target);
                })?;
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => thread::sleep(CHILD_POLL_INTERVAL),
            Err(err) => return Err(err.into()),
        }
    }
    bail!("private server exited")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[cfg(target_os = "macos")]
    #[test]
    fn host_rejects_an_overlong_relay_address_before_launching_codex() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x".repeat(104)).join("relay.sock");
        fs::create_dir(path.parent().unwrap()).unwrap();

        let error = run("unused-codex", &path).unwrap_err();
        assert!(error.to_string().contains("shorter absolute socket path"));
    }

    #[test]
    fn idle_client_can_exchange_one_answer_and_disconnect() {
        // The socket needs a short address even when TMPDIR is a long path.
        let dir = tempfile::Builder::new()
            .prefix("latch-codex-host-")
            .tempdir_in("/tmp")
            .unwrap();
        let path = dir.path().join("upstream");
        let listener = UnixListener::bind(&path).unwrap();
        let (mut client, stream) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || forward(stream, &path));
        let (mut server, _) = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        thread::sleep(CHILD_POLL_INTERVAL);
        server.write_all(b"request").unwrap();
        let mut frame = [0; 7];
        client.read_exact(&mut frame).unwrap();
        assert_eq!(&frame, b"request");
        client.write_all(b"decline").unwrap();
        server.read_exact(&mut frame).unwrap();
        assert_eq!(&frame, b"decline");
        drop(client);
        assert_eq!(server.read(&mut frame).unwrap(), 0);
        worker.join().unwrap().unwrap();
    }
}
