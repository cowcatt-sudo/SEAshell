use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tshell_core::russh;
use tshell_core::russh::client;
use tshell_core::russh::ChannelMsg;
use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter};
use tokio::process::Child;
use tokio::sync::{mpsc, OnceCell, RwLock, Semaphore};
use tshell_core::monitor::MonitorDeltaState;
use tshell_core::sftp::{fetch_id_maps, open_sftp_backend, IdMaps, SftpBackend};
use tshell_core::ssh::AnySshHandler;
use tshell_core::tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::db::Database;

const MAX_SHELL_SESSIONS_PER_CONN: usize = 16;
const MAX_CONCURRENT_TRANSFERS: usize = 3;

pub enum ShellControl {
    Write(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Close,
}

pub struct SessionRoute {
    pub tx: mpsc::Sender<ShellControl>,
}

pub struct ConnEntry {
    pub handle: Arc<client::Handle<AnySshHandler>>,
    pub tsh_child: tokio::sync::Mutex<Option<Child>>,
    pub tsh_stderr: Option<Arc<Mutex<String>>>,
    pub session_ids: tokio::sync::Mutex<Vec<String>>,
    pub monitor_state: tokio::sync::Mutex<MonitorDeltaState>,
    pub sftp: OnceCell<SftpBackend>,
    pub id_maps: OnceCell<IdMaps>,
    pub manually_closed: std::sync::atomic::AtomicBool,
}

impl ConnEntry {
    pub async fn get_sftp_backend(&self) -> &SftpBackend {
        self.sftp
            .get_or_init(|| async { open_sftp_backend(&self.handle).await })
            .await
    }

    pub async fn get_id_maps(&self) -> &IdMaps {
        self.id_maps
            .get_or_init(|| async { fetch_id_maps(&self.handle).await })
            .await
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferProgressEvent {
    pub task_id: String,
    pub conn_id: String,
    pub direction: String, // "upload" | "download"
    pub local_path: String,
    pub remote_path: String,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    pub speed_bytes_per_sec: f64,
    pub eta_seconds: Option<f64>,
    pub status: String, // "queued" | "running" | "completed" | "failed" | "cancelled"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnStateEvent {
    pub conn_id: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
}

pub struct AppState {
    pub db: Arc<Mutex<Database>>,
    pub conns: Arc<RwLock<HashMap<String, Arc<ConnEntry>>>>,
    pub sessions: Arc<RwLock<HashMap<String, SessionRoute>>>,
    pub nodes_last_refresh: Arc<Mutex<Option<Instant>>>,
    pub transfer_sem: Arc<Semaphore>,
    pub transfer_cancels: Arc<RwLock<HashMap<String, CancellationToken>>>,
}

impl AppState {
    pub fn new(db: Database) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
            conns: Arc::new(RwLock::new(HashMap::new())),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            nodes_last_refresh: Arc::new(Mutex::new(None)),
            transfer_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_TRANSFERS)),
            transfer_cancels: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn register_conn(
        &self,
        app: AppHandle,
        conn_id: String,
        handle: client::Handle<AnySshHandler>,
        tsh_child: Option<Child>,
        tsh_stderr: Option<Arc<Mutex<String>>>,
    ) {
        // If an older connection with the same conn_id exists, cleanly tear it down first
        if self.conns.read().await.contains_key(&conn_id) {
            let _ = self.disconnect_conn(&conn_id).await;
        }

        let entry = Arc::new(ConnEntry {
            handle: Arc::new(handle),
            tsh_child: tokio::sync::Mutex::new(tsh_child),
            tsh_stderr,
            session_ids: tokio::sync::Mutex::new(Vec::new()),
            monitor_state: tokio::sync::Mutex::new(MonitorDeltaState::default()),
            sftp: OnceCell::new(),
            id_maps: OnceCell::new(),
            manually_closed: std::sync::atomic::AtomicBool::new(false),
        });

        self.conns
            .write()
            .await
            .insert(conn_id.clone(), Arc::clone(&entry));

        let _ = app.emit(
            "tshell://conn-state",
            ConnStateEvent {
                conn_id: conn_id.clone(),
                state: "connected".to_string(),
                error: None,
                error_kind: None,
            },
        );

        // Background disconnect watcher: monitors handle close / tsh child exit
        let conns = Arc::clone(&self.conns);
        let sessions = Arc::clone(&self.sessions);
        let entry_bg = Arc::clone(&entry);
        tokio::spawn(async move {
            let (closed, child_exit) = loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let closed = entry_bg.handle.is_closed();
                let child_exit = {
                    let mut guard = entry_bg.tsh_child.lock().await;
                    match guard.as_mut() {
                        Some(child) => match child.try_wait() {
                            Ok(Some(status)) => Some(status),
                            _ => None,
                        },
                        None => None,
                    }
                };
                if closed || child_exit.is_some() {
                    break (closed, child_exit);
                }
            };

            let child_exited = child_exit.is_some();

            // Only remove from map if it is still this exact ConnEntry instance
            let removed_self = {
                let mut map = conns.write().await;
                if map
                    .get(&conn_id)
                    .is_some_and(|existing| Arc::ptr_eq(existing, &entry_bg))
                {
                    map.remove(&conn_id);
                    true
                } else {
                    false
                }
            };

            let manual = entry_bg
                .manually_closed
                .load(std::sync::atomic::Ordering::SeqCst);

            let stderr_preview: String = entry_bg
                .tsh_stderr
                .as_ref()
                .and_then(|m| m.lock().ok())
                .map(|s| {
                    let trimmed = s.trim();
                    let mut end = trimmed.len().min(512);
                    while end > 0 && !trimmed.is_char_boundary(end) {
                        end -= 1;
                    }
                    trimmed[..end].to_string()
                })
                .unwrap_or_default();

            tracing::warn!(
                conn_id = %conn_id,
                handle_closed = closed,
                child_exited,
                child_exit = ?child_exit,
                tsh_stderr = %stderr_preview,
                manual,
                removed_self,
                "connection watcher detected disconnect; cleaning up sessions and sftp"
            );

            let sids: Vec<String> = {
                let mut sguard = entry_bg.session_ids.lock().await;
                std::mem::take(&mut *sguard)
            };
            {
                let mut smap = sessions.write().await;
                for sid in sids {
                    if let Some(route) = smap.remove(&sid) {
                        let _ = route.tx.try_send(ShellControl::Close);
                    }
                }
            }
            if let Some(SftpBackend::Native(sftp)) = entry_bg.sftp.get() {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(400),
                    sftp.close(),
                )
                .await;
            }
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(400),
                entry_bg.handle.disconnect(
                    russh::Disconnect::ByApplication,
                    "connection closed",
                    "en",
                ),
            )
            .await;
            if let Some(mut child) = entry_bg.tsh_child.lock().await.take() {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(300),
                    child.wait(),
                )
                .await;
                let _ = child.kill().await;
            }

            if removed_self && !manual {
                let _ = app.emit(
                    "tshell://conn-state",
                    ConnStateEvent {
                        conn_id,
                        state: "disconnected".to_string(),
                        error: Some("连接已断开".to_string()),
                        error_kind: Some("network".to_string()),
                    },
                );
            }
        });
    }

    pub async fn disconnect_conn(&self, conn_id: &str) -> Result<(), String> {
        let entry = self.conns.write().await.remove(conn_id);
        let Some(entry) = entry else {
            return Ok(());
        };
        entry
            .manually_closed
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let sids: Vec<String> = {
            let mut sguard = entry.session_ids.lock().await;
            std::mem::take(&mut *sguard)
        };
        {
            let mut smap = self.sessions.write().await;
            for sid in sids {
                if let Some(route) = smap.remove(&sid) {
                    let _ = route.tx.send(ShellControl::Close).await;
                }
            }
        }
        // Give shell channels a brief moment to send EOF/close, then close SFTP & flush SSH DISCONNECT
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        if let Some(SftpBackend::Native(sftp)) = entry.sftp.get() {
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                sftp.close(),
            )
            .await;
        }
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            entry
                .handle
                .disconnect(russh::Disconnect::ByApplication, "user disconnect", "en"),
        )
        .await;
        if let Some(mut child) = entry.tsh_child.lock().await.take() {
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(400),
                child.wait(),
            )
            .await;
            let _ = child.kill().await;
        }
        Ok(())
    }

    pub async fn disconnect_all(&self) {
        let conn_ids: Vec<String> = self.conns.read().await.keys().cloned().collect();
        for conn_id in conn_ids {
            let _ = self.disconnect_conn(&conn_id).await;
        }
    }

    pub async fn close_shell_session(&self, session_id: &str) {
        if let Some(route) = self.sessions.write().await.remove(session_id) {
            let _ = route.tx.send(ShellControl::Close).await;
        }
    }

    pub async fn open_shell(
        &self,
        conn_id: &str,
        cols: u32,
        rows: u32,
        replace_session_id: Option<String>,
        on_output: Channel<InvokeResponseBody>,
    ) -> Result<String, String> {
        let entry = self
            .conns
            .read()
            .await
            .get(conn_id)
            .cloned()
            .ok_or_else(|| format!("connection '{conn_id}' not found"))?;

        if let Some(old_sid) = replace_session_id.filter(|s| !s.is_empty()) {
            self.close_shell_session(&old_sid).await;
            entry
                .session_ids
                .lock()
                .await
                .retain(|id| id != &old_sid);
        }

        {
            let active_count = entry.session_ids.lock().await.len();
            if active_count >= MAX_SHELL_SESSIONS_PER_CONN {
                tracing::warn!(
                    conn_id = %conn_id,
                    active_count,
                    limit = MAX_SHELL_SESSIONS_PER_CONN,
                    "shell_open rejected: session limit exceeded"
                );
                return Err("该连接终端会话过多，请关闭部分标签页".to_string());
            }
        }

        let mut ch = entry
            .handle
            .channel_open_session()
            .await
            .map_err(|e| format!("open shell channel failed: {e}"))?;

        ch.request_pty(false, "xterm-256color", cols, rows, 0, 0, &[])
            .await
            .map_err(|e| format!("request_pty failed: {e}"))?;

        ch.request_shell(false)
            .await
            .map_err(|e| format!("request_shell failed: {e}"))?;

        let session_id = Uuid::new_v4().to_string();
        let (tx, mut rx) = mpsc::channel::<ShellControl>(256);

        self.sessions
            .write()
            .await
            .insert(session_id.clone(), SessionRoute { tx });
        entry.session_ids.lock().await.push(session_id.clone());

        let sessions_bg = Arc::clone(&self.sessions);
        let entry_bg = Arc::clone(&entry);
        let sid_bg = session_id.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    msg = ch.wait() => {
                        match msg {
                            Some(ChannelMsg::Data { data }) => {
                                if on_output.send(InvokeResponseBody::Raw(data.to_vec())).is_err() {
                                    break;
                                }
                            }
                            Some(ChannelMsg::ExtendedData { data, .. }) => {
                                if on_output.send(InvokeResponseBody::Raw(data.to_vec())).is_err() {
                                    break;
                                }
                            }
                            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                            _ => {}
                        }
                    }
                    ctrl = rx.recv() => {
                        match ctrl {
                            Some(ShellControl::Write(bytes)) => {
                                if ch.data(&bytes[..]).await.is_err() {
                                    break;
                                }
                            }
                            Some(ShellControl::Resize { cols, rows }) => {
                                let _ = ch.window_change(cols, rows, 0, 0).await;
                            }
                            Some(ShellControl::Close) | None => {
                                let _ = ch.eof().await;
                                let _ = ch.close().await;
                                break;
                            }
                        }
                    }
                }
            }

            // Session-scoped cleanup only; never tears down the parent connection.
            sessions_bg.write().await.remove(&sid_bg);
            entry_bg
                .session_ids
                .lock()
                .await
                .retain(|id| id != &sid_bg);
        });

        Ok(session_id)
    }
}
