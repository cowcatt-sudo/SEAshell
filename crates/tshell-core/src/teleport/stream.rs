use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Combines an `AsyncRead` and `AsyncWrite` into a single bidirectional stream
/// while capturing the first 512 bytes read for handshake diagnostics.
pub struct StdioStream<R, W> {
    reader: R,
    writer: W,
    initial_stdout: Arc<Mutex<Vec<u8>>>,
}

impl<R, W> StdioStream<R, W> {
    pub fn new(reader: R, writer: W) -> (Self, Arc<Mutex<Vec<u8>>>) {
        let initial_stdout = Arc::new(Mutex::new(Vec::with_capacity(512)));
        (
            Self {
                reader,
                writer,
                initial_stdout: Arc::clone(&initial_stdout),
            },
            initial_stdout,
        )
    }
}

impl<R: AsyncRead + Unpin, W: Unpin> AsyncRead for StdioStream<R, W> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let res = Pin::new(&mut self.reader).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &res {
            let new_bytes = &buf.filled()[before..];
            if new_bytes.is_empty() {
                tracing::warn!(target: "tsh_stream", "tsh proxy ssh stdout reached EOF");
            } else if let Ok(mut guard) = self.initial_stdout.lock() {
                if guard.len() < 512 {
                    let take = (512 - guard.len()).min(new_bytes.len());
                    guard.extend_from_slice(&new_bytes[..take]);
                }
            }
        }
        res
    }
}

impl<R: Unpin, W: AsyncWrite + Unpin> AsyncWrite for StdioStream<R, W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.writer).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_shutdown(cx)
    }
}

pub struct SpawnedTshProxy {
    pub stream: StdioStream<ChildStdout, ChildStdin>,
    pub child: Child,
    pub initial_stdout: Arc<Mutex<Vec<u8>>>,
    pub stderr_log: Arc<Mutex<String>>,
}

/// Spawns `tsh proxy ssh --cluster=<cluster> <login>@<hostname>:3022` with
/// `TELEPORT_TLS_ROUTING_CONN_UPGRADE=true` and wraps its stdio pipes into `StdioStream`.
pub fn spawn_tsh_proxy_ssh(
    tsh_path: &str,
    cluster: &str,
    login: &str,
    hostname: &str,
) -> io::Result<SpawnedTshProxy> {
    let mut cmd = Command::new(tsh_path);
    cmd.args([
        "proxy",
        "ssh",
        &format!("--cluster={cluster}"),
        &format!("{login}@{hostname}:3022"),
    ])
    .env("TELEPORT_TLS_ROUTING_CONN_UPGRADE", "true")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW = 0x08000000
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = cmd.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("failed to take tsh stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("failed to take tsh stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("failed to take tsh stderr"))?;

    let stderr_log = Arc::new(Mutex::new(String::new()));
    let stderr_log_bg = Arc::clone(&stderr_log);
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match stderr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    tracing::warn!(target: "tsh_stderr", "{}", chunk.trim_end());
                    if let Ok(mut log) = stderr_log_bg.lock() {
                        if log.len() < 16 * 1024 {
                            log.push_str(&chunk);
                        }
                    }
                }
            }
        }
    });

    let (stream, initial_stdout) = StdioStream::new(stdout, stdin);

    Ok(SpawnedTshProxy {
        stream,
        child,
        initial_stdout,
        stderr_log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn test_stdio_stream_read_write_and_512b_capture() {
        let (r_client, mut r_server) = tokio::io::duplex(1024);
        let (mut w_server, w_client) = tokio::io::duplex(1024);

        let (mut stream, captured) = StdioStream::new(r_client, w_client);

        stream.write_all(b"SSH-2.0-russh\r\n").await.unwrap();
        stream.flush().await.unwrap();
        let mut wbuf = [0u8; 32];
        let wn = w_server.read(&mut wbuf).await.unwrap();
        assert_eq!(&wbuf[..wn], b"SSH-2.0-russh\r\n");

        r_server.write_all(b"SSH-2.0-Teleport\r\n").await.unwrap();
        let mut rbuf = [0u8; 32];
        let rn = stream.read(&mut rbuf).await.unwrap();
        assert_eq!(&rbuf[..rn], b"SSH-2.0-Teleport\r\n");

        let guard = captured.lock().unwrap();
        assert_eq!(&guard[..], b"SSH-2.0-Teleport\r\n");
    }
}
