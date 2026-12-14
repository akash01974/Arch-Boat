use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use archboat_core::config::{Config, Paths};
use archboat_core::desktop_session::CONTAINER_VNC_SOCKET;
use archboat_core::docker::current_uid_gid;
use tauri::ipc::Channel;

const READ_CHUNK_SIZE: usize = 64 * 1024;

enum ActiveBridge {
    Unix {
        stream: UnixStream,
        reader: Option<JoinHandle<()>>,
    },
    Exec {
        child: Child,
        stdin: Option<ChildStdin>,
        reader: Option<JoinHandle<()>>,
    },
}

/// Shared Tauri state holding the active RFB bridge connection (Unix socket or `docker exec`).
#[derive(Default, Clone)]
pub struct DesktopBridgeState {
    inner: Arc<Mutex<Option<ActiveBridge>>>,
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    channel: Channel<Vec<u8>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = vec![0u8; READ_CHUNK_SIZE];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if channel.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })
}

fn shutdown_bridge(bridge: ActiveBridge) {
    match bridge {
        ActiveBridge::Unix { stream, reader } => {
            let _ = stream.shutdown(Shutdown::Both);
            drop(stream);
            if let Some(handle) = reader {
                let _ = handle.join();
            }
        }
        ActiveBridge::Exec {
            mut child,
            stdin,
            reader,
        } => {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            if let Some(handle) = reader {
                let _ = handle.join();
            }
        }
    }
}

/// Connect to the container's `Xvnc` RFB Unix socket (or fall back to `docker exec -i ... socat`)
/// and stream raw RFB bytes to the frontend via `channel`.
pub fn connect(
    state: &DesktopBridgeState,
    paths: &Paths,
    cfg: &Config,
    channel: Channel<Vec<u8>>,
) -> Result<(), String> {
    disconnect(state);

    let host_sock = paths.desktop_dir.join("vnc.sock");
    if host_sock.exists() {
        if let Ok(stream) = UnixStream::connect(&host_sock) {
            let reader_stream = stream
                .try_clone()
                .map_err(|e| format!("Failed to clone VNC Unix socket handle: {e}"))?;
            let reader = spawn_reader(reader_stream, channel);
            let mut guard = state
                .inner
                .lock()
                .map_err(|_| "Desktop bridge state lock poisoned".to_string())?;
            *guard = Some(ActiveBridge::Unix {
                stream,
                reader: Some(reader),
            });
            return Ok(());
        }
    }

    let (uid, gid) = current_uid_gid();
    let target = format!("UNIX-CONNECT:{CONTAINER_VNC_SOCKET}");
    let mut child = Command::new("docker")
        .args([
            "exec",
            "-i",
            "--user",
            &format!("{uid}:{gid}"),
            &cfg.container_name,
            "socat",
            "STDIO",
            &target,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to spawn docker exec socat RFB bridge: {e}"))?;

    let stdin = child.stdin.take().ok_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        "Failed to capture stdin for docker exec socat bridge".to_string()
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        "Failed to capture stdout for docker exec socat bridge".to_string()
    })?;

    let reader = spawn_reader(stdout, channel);
    let mut guard = state
        .inner
        .lock()
        .map_err(|_| "Desktop bridge state lock poisoned".to_string())?;
    *guard = Some(ActiveBridge::Exec {
        child,
        stdin: Some(stdin),
        reader: Some(reader),
    });

    Ok(())
}

/// Write raw RFB bytes from the frontend to the active VNC stream or `docker exec` child stdin.
pub fn send_bytes(state: &DesktopBridgeState, bytes: Vec<u8>) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }
    let mut guard = state
        .inner
        .lock()
        .map_err(|_| "Desktop bridge state lock poisoned".to_string())?;
    let bridge = guard
        .as_mut()
        .ok_or_else(|| "Desktop bridge is not connected".to_string())?;

    match bridge {
        ActiveBridge::Unix { stream, .. } => {
            stream
                .write_all(&bytes)
                .map_err(|e| format!("Failed to write to VNC socket: {e}"))?;
            stream
                .flush()
                .map_err(|e| format!("Failed to flush VNC socket: {e}"))?;
        }
        ActiveBridge::Exec { stdin, .. } => {
            let writer = stdin
                .as_mut()
                .ok_or_else(|| "Desktop bridge stdin is closed".to_string())?;
            writer
                .write_all(&bytes)
                .map_err(|e| format!("Failed to write to docker exec bridge: {e}"))?;
            writer
                .flush()
                .map_err(|e| format!("Failed to flush docker exec bridge: {e}"))?;
        }
    }
    Ok(())
}

/// Disconnect any active RFB bridge session and reap its reader thread / child process.
pub fn disconnect(state: &DesktopBridgeState) {
    let previous = match state.inner.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    if let Some(bridge) = previous {
        shutdown_bridge(bridge);
    }
}
