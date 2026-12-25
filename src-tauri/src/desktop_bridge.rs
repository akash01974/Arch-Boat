use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use archboat_core::config::{Config, Paths};
use archboat_core::desktop_session::{enable_local_cursor, LocalCursor, CONTAINER_VNC_SOCKET};
use archboat_core::docker::current_uid_gid;
use tauri::ipc::{Channel, Response};

const READ_CHUNK_SIZE: usize = 128 * 1024;
const WINDOW_BYTES: usize = 4 * 1024 * 1024;

// Channel::send queues raw data in Tauri until the WebView fetches it. Bound
// that queue even when noVNC negotiated continuous framebuffer updates.
#[derive(Default)]
struct ReceiveWindow {
    state: Mutex<WindowState>,
    available: Condvar,
}

#[derive(Default)]
struct WindowState {
    pending: usize,
    closed: bool,
}

impl ReceiveWindow {
    fn reserve(&self, bytes: usize) -> bool {
        let Ok(guard) = self.state.lock() else {
            return false;
        };
        let Ok(mut state) = self
            .available
            .wait_while(guard, |s| !s.closed && s.pending + bytes > WINDOW_BYTES)
        else {
            return false;
        };
        if state.closed {
            return false;
        }
        state.pending += bytes;
        true
    }

    fn acknowledge(&self, bytes: usize) {
        if let Ok(mut state) = self.state.lock() {
            state.pending = state.pending.saturating_sub(bytes);
            self.available.notify_one();
        }
    }

    fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            self.available.notify_all();
        }
    }
}

fn spawn_reader(
    mut reader: impl Read + Send + 'static,
    channel: Channel<Response>,
    window: Arc<ReceiveWindow>,
    cursor: Option<LocalCursor>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = vec![0u8; READ_CHUNK_SIZE];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if !window.reserve(n) || channel.send(Response::new(buf[..n].to_vec())).is_err()
                    {
                        break;
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        // The JS channel has no close callback. A zero-length read cannot
        // contain any RFB traffic and remains ordered after all queued bytes.
        let _ = channel.send(Response::new(Vec::<u8>::new()));
        drop(cursor);
    })
}

enum Endpoint {
    Unix(UnixStream),
    Exec(Child),
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        match self {
            Self::Unix(stream) => {
                let _ = stream.shutdown(Shutdown::Both);
            }
            Self::Exec(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

struct BridgeIo {
    endpoint: Endpoint,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

impl BridgeIo {
    fn unix(stream: UnixStream) -> std::io::Result<Self> {
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        Ok(Self {
            reader: Box::new(stream.try_clone()?),
            writer: Box::new(stream.try_clone()?),
            endpoint: Endpoint::Unix(stream),
        })
    }

    fn open(host_socket: Option<&Path>, cfg: &Config) -> Result<Self, String> {
        if let Some(stream) = host_socket.and_then(|socket| UnixStream::connect(socket).ok()) {
            return Self::unix(stream).map_err(|err| format!("Opening VNC stream failed: {err}"));
        }

        let (uid, gid) = current_uid_gid();
        let mut child = Command::new("docker")
            .args([
                "exec",
                "-i",
                "--user",
                &format!("{uid}:{gid}"),
                &cfg.container_name,
                "socat",
                "STDIO",
                &format!("UNIX-CONNECT:{CONTAINER_VNC_SOCKET}"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("Opening guest VNC stream failed: {err}"))?;
        let (Some(reader), Some(writer)) = (child.stdout.take(), child.stdin.take()) else {
            drop(Endpoint::Exec(child));
            return Err("Missing socat pipes".into());
        };
        Ok(Self {
            endpoint: Endpoint::Exec(child),
            reader: Box::new(reader),
            writer: Box::new(writer),
        })
    }
}

struct ActiveBridge {
    id: u32,
    endpoint: Option<Endpoint>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    reader: Option<JoinHandle<()>>,
    window: Arc<ReceiveWindow>,
}

impl ActiveBridge {
    fn new(io: BridgeIo, channel: Channel<Response>, cursor: Option<LocalCursor>) -> Self {
        let window = Arc::new(ReceiveWindow::default());
        Self {
            id: channel.id(),
            endpoint: Some(io.endpoint),
            writer: Arc::new(Mutex::new(io.writer)),
            reader: Some(spawn_reader(io.reader, channel, window.clone(), cursor)),
            window,
        }
    }
}

impl Drop for ActiveBridge {
    fn drop(&mut self) {
        self.window.close();
        drop(self.endpoint.take());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[derive(Default, Clone)]
pub struct DesktopBridgeState {
    // Serialize cursor restoration and acquisition without blocking the
    // WebView's acknowledgement handler on Docker or the reader thread.
    lifecycle: Arc<Mutex<()>>,
    inner: Arc<Mutex<Option<ActiveBridge>>>,
}

pub fn connect(
    state: &DesktopBridgeState,
    paths: &Paths,
    cfg: &Config,
    channel: Channel<Response>,
    local_cursor: bool,
) -> Result<bool, String> {
    // Restore the old session before acquiring the new guest cursor guard.
    let _lifecycle = state
        .lifecycle
        .lock()
        .map_err(|_| "Desktop bridge lock poisoned")?;
    close_active(state, None);
    let status = archboat_core::desktop_session::desktop_runtime(paths, cfg).map_err(|e| e.to_string())?;
    if !status.socket_ready {
        return Err(status.health_issue.unwrap_or_else(|| "The private desktop is not running.".into()));
    }
    let cursor = if local_cursor && status.active_wm.as_deref() == Some("hyprland") {
        enable_local_cursor(cfg)
    } else {
        None
    };
    let io = BridgeIo::open(status.host_socket_path.as_deref(), cfg)?;
    let use_arrow = cursor.is_some();
    let mut active = state.inner.lock().map_err(|_| "Desktop bridge lock poisoned")?;
    *active = Some(ActiveBridge::new(io, channel, cursor));
    Ok(use_arrow)
}

pub fn send_bytes(state: &DesktopBridgeState, id: u32, bytes: &[u8]) -> Result<(), String> {
    // Do not hold the state lock during a potentially blocking write. A
    // concurrent disconnect must still be able to shut the endpoint down.
    let writer = state
        .inner
        .lock()
        .map_err(|_| "Desktop bridge lock poisoned")?
        .as_ref()
        .filter(|bridge| bridge.id == id)
        .ok_or("Desktop connection has closed")?
        .writer
        .clone();
    let mut writer = writer.lock().map_err(|_| "Desktop writer lock poisoned")?;
    writer
        .write_all(bytes)
        .map_err(|err| format!("Writing to desktop failed: {err}"))
}

pub fn acknowledge(state: &DesktopBridgeState, id: u32, bytes: usize) {
    if let Ok(active) = state.inner.lock() {
        if let Some(bridge) = active.as_ref().filter(|b| b.id == id) {
            bridge.window.acknowledge(bytes);
        }
    }
}

fn close_active(state: &DesktopBridgeState, id: Option<u32>) {
    let mut active = state.inner.lock().unwrap_or_else(|err| err.into_inner());
    if id.is_none() || active.as_ref().map(|b| b.id) == id {
        let previous = active.take();
        drop(active);
        drop(previous);
    }
}

pub fn disconnect_channel(state: &DesktopBridgeState, id: u32) {
    let _lifecycle = state.lifecycle.lock().unwrap_or_else(|err| err.into_inner());
    close_active(state, Some(id));
}

pub fn disconnect(state: &DesktopBridgeState) {
    let _lifecycle = state.lifecycle.lock().unwrap_or_else(|err| err.into_inner());
    close_active(state, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::mpsc;
    use std::time::Duration;
    use tauri::ipc::InvokeResponseBody;

    #[test]
    fn binary_reader_reports_eof_after_the_last_data_chunk() {
        let (tx, rx) = mpsc::channel();
        let channel = Channel::new(move |payload| {
            let InvokeResponseBody::Raw(bytes) = payload else {
                panic!("expected binary IPC")
            };
            tx.send(bytes).unwrap();
            Ok(())
        });
        let data = vec![0xff; READ_CHUNK_SIZE + 3];
        let reader = spawn_reader(Cursor::new(data.clone()), channel, Arc::default(), None);
        reader.join().unwrap();
        let messages: Vec<_> = rx.iter().collect();
        assert_eq!(messages.last(), Some(&vec![]));
        assert_eq!(messages.concat(), data);
    }

    #[test]
    fn a_closed_server_is_detected_without_an_input_write() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::channel();
        let reader = spawn_reader(
            receiver,
            Channel::new(move |payload| {
                if matches!(payload, InvokeResponseBody::Raw(ref bytes) if bytes.is_empty()) {
                    tx.send(()).unwrap();
                }
                Ok(())
            }),
            Arc::default(),
            None,
        );
        drop(sender);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        reader.join().unwrap();
    }

    #[test]
    fn a_stalled_webview_applies_backpressure_and_disconnect_unblocks_it() {
        let window = Arc::new(ReceiveWindow::default());
        let (tx, rx) = mpsc::channel();
        let channel = Channel::new(move |payload| {
            if let InvokeResponseBody::Raw(bytes) = payload {
                tx.send(bytes.len()).unwrap();
            }
            Ok(())
        });
        let reader = spawn_reader(
            Cursor::new(vec![1; WINDOW_BYTES + 2 * READ_CHUNK_SIZE]),
            channel,
            window.clone(),
            None,
        );
        for _ in 0..WINDOW_BYTES / READ_CHUNK_SIZE {
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                READ_CHUNK_SIZE
            );
        }
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        window.acknowledge(READ_CHUNK_SIZE);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            READ_CHUNK_SIZE
        );
        window.close();
        reader.join().unwrap();
        assert!(rx.iter().all(|len| len == 0));
    }

    #[test]
    fn stale_input_and_disconnect_cannot_affect_a_new_connection() {
        let state = DesktopBridgeState::default();
        let (mut server, stream) = UnixStream::pair().unwrap();
        let channel = Channel::new(|_| Ok(()));
        let id = channel.id();
        let old = id.wrapping_add(1);
        let io = BridgeIo::unix(stream).unwrap();
        *state.inner.lock().unwrap() = Some(ActiveBridge::new(io, channel, None));
        assert!(send_bytes(&state, old, b"old").is_err());
        disconnect_channel(&state, old);
        send_bytes(&state, id, b"new").unwrap();
        let mut data = [0; 3];
        server.read_exact(&mut data).unwrap();
        assert_eq!(&data, b"new");
        disconnect_channel(&state, id);
        assert_eq!(server.read(&mut data).unwrap(), 0);
    }
}
