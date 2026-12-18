use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody, Request};
use tauri::{AppHandle, Emitter, State};
use tshell_core::monitor::{
    parse_sample, parse_static, MonitorSample, MonitorStatic, MONITOR_SAMPLE_CMD,
    MONITOR_STATIC_CMD,
};
use tshell_core::sftp::{
    exec_raw_stdout, exec_write_stdin, parse_ls_fallback, sftp_chmod_native,
    sftp_download_streaming, sftp_list_native, sftp_read_range_native, sftp_remove_native,
    sftp_stat_native, sftp_upload_streaming, sftp_write_range_native, shell_quote, FileEntry,
    SftpBackend, SftpListResult, SftpReadResult, MAX_EDITOR_BYTES,
};
use tshell_core::ssh::{connect_direct, connect_teleport, exec_command, ConnectErrorKind};
use tshell_core::teleport::{
    extract_proxy_host, get_tsh_status, list_tsh_nodes, resolve_tsh_path, spawn_tsh_login,
    TshStatusActive,
};
use tshell_core::tokio_util::sync::CancellationToken;

use crate::db::{AppSettings, CmdCategory, CmdItem, CmdsBundle, HostNodeDto, NodeGroup};
use crate::manager::{AppState, ShellControl, TransferProgressEvent};

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ConnectRequest {
    #[serde(rename_all = "camelCase")]
    Teleport {
        conn_id: String,
        tsh_path: Option<String>,
        cluster: String,
        proxy: String,
        teleport_user: String,
        login: String,
        hostname: String,
        #[serde(default)]
        extra_principals: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Direct {
        conn_id: String,
        host: String,
        port: u16,
        username: String,
        password: Option<String>,
        private_key_pem: Option<String>,
        passphrase: Option<String>,
        accept_fingerprint: Option<String>,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectResponse {
    pub conn_id: String,
    pub state: String,
    pub host_fingerprint: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellOpenResponse {
    pub session_id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u32,
    pub elapsed_ms: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PingResult {
    pub elapsed_ms: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TeleportStatusResponse {
    pub logged_in: bool,
    pub active: Option<TshStatusActive>,
    pub proxy_host: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodesListResponse {
    pub nodes: Vec<HostNodeDto>,
    pub groups: Vec<NodeGroup>,
    pub new_count: usize,
}

// ============================================================
// 核心 8 个 SSH Commands
// ============================================================

#[tauri::command]
pub async fn connect(
    app: AppHandle,
    state: State<'_, AppState>,
    req: ConnectRequest,
) -> Result<ConnectResponse, String> {
    match req {
        ConnectRequest::Teleport {
            conn_id,
            tsh_path,
            cluster,
            proxy,
            teleport_user,
            login,
            hostname,
            extra_principals,
        } => {
            let proxy_host = extract_proxy_host(&proxy, &cluster);
            match connect_teleport(
                tsh_path.as_deref(),
                &cluster,
                &proxy_host,
                &teleport_user,
                &login,
                &hostname,
                &extra_principals,
            )
            .await
            {
                Ok(conn) => {
                    let fp = conn.host_fingerprint.clone();
                    state
                        .register_conn(
                            app,
                            conn_id.clone(),
                            conn.handle,
                            conn.tsh_child,
                            conn.tsh_stderr,
                        )
                        .await;
                    Ok(ConnectResponse {
                        conn_id,
                        state: "connected".to_string(),
                        host_fingerprint: fp,
                    })
                }
                Err(e) => {
                    let err_kind = match e.kind {
                        ConnectErrorKind::AccessDenied => "access_denied",
                        ConnectErrorKind::CertExpired => "cert_expired",
                        ConnectErrorKind::HostKeyRejected => "host_key_rejected",
                        ConnectErrorKind::TshAbnormal => "tsh_abnormal",
                        ConnectErrorKind::Network => "network",
                    };
                    Err(format!("[{err_kind}] {}", e.message))
                }
            }
        }
        ConnectRequest::Direct {
            conn_id,
            host,
            port,
            username,
            password,
            private_key_pem,
            passphrase,
            accept_fingerprint,
        } => {
            match connect_direct(
                &host,
                port,
                &username,
                password.as_deref(),
                private_key_pem.as_deref(),
                passphrase.as_deref(),
                accept_fingerprint,
            )
            .await
            {
                Ok(conn) => {
                    let fp = conn.host_fingerprint.clone();
                    state
                        .register_conn(
                            app,
                            conn_id.clone(),
                            conn.handle,
                            conn.tsh_child,
                            conn.tsh_stderr,
                        )
                        .await;
                    Ok(ConnectResponse {
                        conn_id,
                        state: "connected".to_string(),
                        host_fingerprint: fp,
                    })
                }
                Err(e) => {
                    let err_kind = match e.kind {
                        ConnectErrorKind::AccessDenied => "access_denied",
                        ConnectErrorKind::CertExpired => "cert_expired",
                        ConnectErrorKind::HostKeyRejected => "host_key_rejected",
                        ConnectErrorKind::TshAbnormal => "tsh_abnormal",
                        ConnectErrorKind::Network => "network",
                    };
                    Err(format!("[{err_kind}] {}", e.message))
                }
            }
        }
    }
}

#[tauri::command]
pub async fn disconnect(state: State<'_, AppState>, conn_id: String) -> Result<(), String> {
    state.disconnect_conn(&conn_id).await
}

#[tauri::command]
pub async fn shell_open(
    state: State<'_, AppState>,
    conn_id: String,
    cols: u32,
    rows: u32,
    replace_session_id: Option<String>,
    on_output: Channel<InvokeResponseBody>,
) -> Result<ShellOpenResponse, String> {
    let session_id = state
        .open_shell(&conn_id, cols, rows, replace_session_id, on_output)
        .await?;
    Ok(ShellOpenResponse { session_id })
}

#[tauri::command]
pub async fn shell_write(
    state: State<'_, AppState>,
    request: Request<'_>,
) -> Result<(), String> {
    let session_id = request
        .headers()
        .get("x-session-id")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "missing x-session-id header".to_string())?
        .to_string();

    let bytes = match request.body() {
        InvokeBody::Raw(raw) => raw.clone(),
        InvokeBody::Json(_) => return Err("shell_write expects binary InvokeBody::Raw".to_string()),
    };

    let tx = {
        let map = state.sessions.read().await;
        map.get(&session_id).map(|r| r.tx.clone())
    };
    let tx = tx.ok_or_else(|| format!("session '{session_id}' not found"))?;
    tx.send(ShellControl::Write(bytes))
        .await
        .map_err(|_| "session write channel closed".to_string())
}

#[tauri::command]
pub async fn shell_resize(
    state: State<'_, AppState>,
    session_id: String,
    cols: u32,
    rows: u32,
) -> Result<(), String> {
    let tx = {
        let map = state.sessions.read().await;
        map.get(&session_id).map(|r| r.tx.clone())
    };
    if let Some(tx) = tx {
        let _ = tx.send(ShellControl::Resize { cols, rows }).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn shell_close(state: State<'_, AppState>, session_id: String) -> Result<(), String> {
    let tx = {
        let map = state.sessions.read().await;
        map.get(&session_id).map(|r| r.tx.clone())
    };
    if let Some(tx) = tx {
        let _ = tx.send(ShellControl::Close).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn exec(
    state: State<'_, AppState>,
    conn_id: String,
    cmd: String,
    timeout_ms: Option<u64>,
) -> Result<ExecResult, String> {
    let handle = {
        let map = state.conns.read().await;
        map.get(&conn_id).map(|e| e.handle.clone())
    }
    .ok_or_else(|| format!("connection '{conn_id}' not found"))?;

    let (stdout, stderr, exit_code, elapsed_ms) =
        exec_command(&handle, &cmd, timeout_ms.unwrap_or(5000))
            .await
            .map_err(|e| e.to_string())?;

    Ok(ExecResult {
        stdout,
        stderr,
        exit_code,
        elapsed_ms,
    })
}

#[tauri::command]
pub async fn ping(state: State<'_, AppState>, conn_id: String) -> Result<PingResult, String> {
    let handle = {
        let map = state.conns.read().await;
        map.get(&conn_id).map(|e| e.handle.clone())
    }
    .ok_or_else(|| format!("connection '{conn_id}' not found"))?;

    let (_, _, _, elapsed_ms) = exec_command(&handle, "echo", 3000)
        .await
        .map_err(|e| e.to_string())?;
    Ok(PingResult { elapsed_ms })
}

// ============================================================
// M2 监控采集 Commands（单条合并命令 + 静态信息）
// ============================================================

#[tauri::command]
pub async fn monitor_static(
    state: State<'_, AppState>,
    conn_id: String,
) -> Result<MonitorStatic, String> {
    let handle = {
        let map = state.conns.read().await;
        map.get(&conn_id).map(|e| e.handle.clone())
    }
    .ok_or_else(|| format!("connection '{conn_id}' not found"))?;

    let (stdout, _, _, _) = exec_command(&handle, MONITOR_STATIC_CMD, 5000)
        .await
        .map_err(|e| e.to_string())?;
    Ok(parse_static(&stdout))
}

#[tauri::command]
pub async fn monitor_sample(
    state: State<'_, AppState>,
    conn_id: String,
) -> Result<MonitorSample, String> {
    let entry = {
        let map = state.conns.read().await;
        map.get(&conn_id).cloned()
    }
    .ok_or_else(|| format!("connection '{conn_id}' not found"))?;

    let (stdout, _, _, _) = exec_command(&entry.handle, MONITOR_SAMPLE_CMD, 5000)
        .await
        .map_err(|e| e.to_string())?;

    let raw = parse_sample(&stdout).map_err(|e| e.to_string())?;
    let now = Instant::now();
    let ts_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;

    let mut delta = entry.monitor_state.lock().await;
    Ok(delta.compute(raw, now, ts_ms))
}

// ============================================================
// M4 SFTP Commands（单连接复用唯一 SftpSession + 自动 exec 降级）
// ============================================================

async fn get_conn(state: &State<'_, AppState>, conn_id: &str) -> Result<Arc<crate::manager::ConnEntry>, String> {
    state
        .conns
        .read()
        .await
        .get(conn_id)
        .cloned()
        .ok_or_else(|| format!("connection '{conn_id}' not found"))
}

#[tauri::command]
pub fn default_download_dir() -> String {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .to_string_lossy()
        .into_owned()
}

#[tauri::command]
pub async fn sftp_list(
    state: State<'_, AppState>,
    conn_id: String,
    path: String,
) -> Result<SftpListResult, String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => {
            let id_maps = entry.get_id_maps().await;
            let entries = sftp_list_native(sftp, &path, id_maps)
                .await
                .map_err(|e| format!("{e:#}"))?;
            Ok(SftpListResult {
                entries,
                mode: "sftp".to_string(),
            })
        }
        SftpBackend::Fallback => {
            let cmd = format!("ls -la --time-style=+%s -- {}", shell_quote(&path));
            let (stdout, stderr, code, _) = exec_command(&entry.handle, &cmd, 15_000)
                .await
                .map_err(|e| e.to_string())?;
            if code != 0 && stdout.trim().is_empty() {
                return Err(format!("ls failed (code {code}): {}", stderr.trim()));
            }
            let entries = parse_ls_fallback(&stdout, &path);
            Ok(SftpListResult {
                entries,
                mode: "fallback".to_string(),
            })
        }
    }
}

#[tauri::command]
pub async fn sftp_stat(
    state: State<'_, AppState>,
    conn_id: String,
    path: String,
) -> Result<FileEntry, String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => {
            let id_maps = entry.get_id_maps().await;
            sftp_stat_native(sftp, &path, id_maps)
                .await
                .map_err(|e| format!("{e:#}"))
        }
        SftpBackend::Fallback => {
            let cmd = format!("ls -ld --time-style=+%s -- {}", shell_quote(&path));
            let (stdout, _, _, _) = exec_command(&entry.handle, &cmd, 10_000)
                .await
                .map_err(|e| e.to_string())?;
            let parent = PathBuf::from(&path)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|| "/".to_string());
            parse_ls_fallback(&stdout, &parent)
                .into_iter()
                .next()
                .ok_or_else(|| format!("stat failed for '{path}'"))
        }
    }
}

#[tauri::command]
pub async fn sftp_mkdir(
    state: State<'_, AppState>,
    conn_id: String,
    path: String,
) -> Result<(), String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => sftp.create_dir(&path).await.map_err(|e| e.to_string()),
        SftpBackend::Fallback => {
            let cmd = format!("mkdir -p -- {}", shell_quote(&path));
            let (_, stderr, code, _) = exec_command(&entry.handle, &cmd, 10_000)
                .await
                .map_err(|e| e.to_string())?;
            if code != 0 {
                return Err(format!("mkdir failed: {}", stderr.trim()));
            }
            Ok(())
        }
    }
}

#[tauri::command]
pub async fn sftp_rename(
    state: State<'_, AppState>,
    conn_id: String,
    old_path: String,
    new_path: String,
) -> Result<(), String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => sftp
            .rename(&old_path, &new_path)
            .await
            .map_err(|e| e.to_string()),
        SftpBackend::Fallback => {
            let cmd = format!("mv -- {} {}", shell_quote(&old_path), shell_quote(&new_path));
            let (_, stderr, code, _) = exec_command(&entry.handle, &cmd, 10_000)
                .await
                .map_err(|e| e.to_string())?;
            if code != 0 {
                return Err(format!("rename failed: {}", stderr.trim()));
            }
            Ok(())
        }
    }
}

#[tauri::command]
pub async fn sftp_remove(
    state: State<'_, AppState>,
    conn_id: String,
    path: String,
    recursive: bool,
) -> Result<(), String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => sftp_remove_native(sftp, &path, recursive)
            .await
            .map_err(|e| format!("{e:#}")),
        SftpBackend::Fallback => {
            let flag = if recursive { "-rf" } else { "-f" };
            let cmd = format!("rm {flag} -- {}", shell_quote(&path));
            let (_, stderr, code, _) = exec_command(&entry.handle, &cmd, 30_000)
                .await
                .map_err(|e| e.to_string())?;
            if code != 0 {
                return Err(format!("remove failed: {}", stderr.trim()));
            }
            Ok(())
        }
    }
}

#[tauri::command]
pub async fn sftp_chmod(
    state: State<'_, AppState>,
    conn_id: String,
    path: String,
    mode_octal: String,
) -> Result<(), String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => sftp_chmod_native(sftp, &path, &mode_octal)
            .await
            .map_err(|e| format!("{e:#}")),
        SftpBackend::Fallback => {
            let cleaned = mode_octal.trim();
            if !cleaned.chars().all(|c| ('0'..='7').contains(&c)) || cleaned.is_empty() {
                return Err(format!("invalid octal mode '{mode_octal}'"));
            }
            let cmd = format!("chmod {cleaned} -- {}", shell_quote(&path));
            let (_, stderr, code, _) = exec_command(&entry.handle, &cmd, 10_000)
                .await
                .map_err(|e| e.to_string())?;
            if code != 0 {
                return Err(format!("chmod failed: {}", stderr.trim()));
            }
            Ok(())
        }
    }
}

#[tauri::command]
pub async fn sftp_read(
    state: State<'_, AppState>,
    conn_id: String,
    path: String,
    offset: u64,
    len: u64,
) -> Result<SftpReadResult, String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => sftp_read_range_native(sftp, &path, offset, len)
            .await
            .map_err(|e| format!("{e:#}")),
        SftpBackend::Fallback => {
            let cmd = format!("cat -- {}", shell_quote(&path));
            let raw = exec_raw_stdout(&entry.handle, &cmd, 20_000)
                .await
                .map_err(|e| e.to_string())?;
            if raw.len() as u64 > MAX_EDITOR_BYTES {
                return Err("文件超过 2MB 编辑器限制".to_string());
            }
            let start = (offset as usize).min(raw.len());
            let end = (start.saturating_add(len as usize)).min(raw.len());
            Ok(SftpReadResult {
                data: raw[start..end].to_vec(),
                eof: end >= raw.len(),
            })
        }
    }
}

#[tauri::command]
pub async fn sftp_write(
    state: State<'_, AppState>,
    conn_id: String,
    path: String,
    offset: u64,
    data: Vec<u8>,
    truncate: bool,
) -> Result<serde_json::Value, String> {
    let entry = get_conn(&state, &conn_id).await?;
    match entry.get_sftp_backend().await {
        SftpBackend::Native(sftp) => {
            let written = sftp_write_range_native(sftp, &path, offset, &data, truncate)
                .await
                .map_err(|e| format!("{e:#}"))?;
            Ok(serde_json::json!({ "written": written }))
        }
        SftpBackend::Fallback => {
            if data.len() as u64 > MAX_EDITOR_BYTES {
                return Err("写入内容超过 2MB 限制".to_string());
            }
            let cmd = format!("cat > {}", shell_quote(&path));
            exec_write_stdin(&entry.handle, &cmd, &data, 20_000)
                .await
                .map_err(|e| e.to_string())?;
            Ok(serde_json::json!({ "written": data.len() }))
        }
    }
}

#[tauri::command]
pub async fn sftp_download(
    app: AppHandle,
    state: State<'_, AppState>,
    conn_id: String,
    task_id: String,
    remote_path: String,
    local_path: String,
) -> Result<(), String> {
    let entry = get_conn(&state, &conn_id).await?;
    let cancel = CancellationToken::new();
    state
        .transfer_cancels
        .write()
        .await
        .insert(task_id.clone(), cancel.clone());

    let sem = Arc::clone(&state.transfer_sem);
    let cancels = Arc::clone(&state.transfer_cancels);

    let _ = app.emit(
        "tshell://transfer-progress",
        TransferProgressEvent {
            task_id: task_id.clone(),
            conn_id: conn_id.clone(),
            direction: "download".to_string(),
            local_path: local_path.clone(),
            remote_path: remote_path.clone(),
            total_bytes: 0,
            transferred_bytes: 0,
            speed_bytes_per_sec: 0.0,
            eta_seconds: None,
            status: "queued".to_string(),
            error: None,
        },
    );

    tokio::spawn(async move {
        let permit = tokio::select! {
            _ = cancel.cancelled() => {
                cancels.write().await.remove(&task_id);
                let _ = app.emit("tshell://transfer-progress", TransferProgressEvent {
                    task_id, conn_id, direction: "download".to_string(),
                    local_path, remote_path, total_bytes: 0, transferred_bytes: 0,
                    speed_bytes_per_sec: 0.0, eta_seconds: None,
                    status: "cancelled".to_string(), error: None,
                });
                return;
            }
            p = sem.acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return,
            }
        };

        let result: Result<u64, String> = match entry.get_sftp_backend().await {
            SftpBackend::Native(sftp) => {
                let app_p = app.clone();
                let tid = task_id.clone();
                let cid = conn_id.clone();
                let lp = local_path.clone();
                let rp = remote_path.clone();
                sftp_download_streaming(
                    sftp,
                    &remote_path,
                    std::path::Path::new(&local_path),
                    cancel.clone(),
                    move |transferred, total, speed| {
                        let eta = if speed > 1.0 && total > transferred {
                            Some((total - transferred) as f64 / speed)
                        } else {
                            None
                        };
                        let _ = app_p.emit(
                            "tshell://transfer-progress",
                            TransferProgressEvent {
                                task_id: tid.clone(),
                                conn_id: cid.clone(),
                                direction: "download".to_string(),
                                local_path: lp.clone(),
                                remote_path: rp.clone(),
                                total_bytes: total,
                                transferred_bytes: transferred,
                                speed_bytes_per_sec: speed,
                                eta_seconds: eta,
                                status: "running".to_string(),
                                error: None,
                            },
                        );
                    },
                )
                .await
                .map_err(|e| e.to_string())
            }
            SftpBackend::Fallback => {
                let cmd = format!("cat -- {}", shell_quote(&remote_path));
                match exec_raw_stdout(&entry.handle, &cmd, 120_000).await {
                    Ok(bytes) => {
                        if cancel.is_cancelled() {
                            Err("cancelled".to_string())
                        } else {
                            let len = bytes.len() as u64;
                            tokio::fs::write(&local_path, &bytes)
                                .await
                                .map(|_| len)
                                .map_err(|e| e.to_string())
                        }
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
        };

        drop(permit);
        cancels.write().await.remove(&task_id);

        match result {
            Ok(total) => {
                let _ = app.emit(
                    "tshell://transfer-progress",
                    TransferProgressEvent {
                        task_id,
                        conn_id,
                        direction: "download".to_string(),
                        local_path,
                        remote_path,
                        total_bytes: total,
                        transferred_bytes: total,
                        speed_bytes_per_sec: 0.0,
                        eta_seconds: Some(0.0),
                        status: "completed".to_string(),
                        error: None,
                    },
                );
            }
            Err(err_msg) => {
                let is_cancel = err_msg.contains("cancelled") || cancel.is_cancelled();
                let _ = app.emit(
                    "tshell://transfer-progress",
                    TransferProgressEvent {
                        task_id,
                        conn_id,
                        direction: "download".to_string(),
                        local_path,
                        remote_path,
                        total_bytes: 0,
                        transferred_bytes: 0,
                        speed_bytes_per_sec: 0.0,
                        eta_seconds: None,
                        status: if is_cancel { "cancelled" } else { "failed" }.to_string(),
                        error: if is_cancel { None } else { Some(err_msg) },
                    },
                );
            }
        }
    });

    Ok(())
}

#[tauri::command]
pub async fn sftp_upload(
    app: AppHandle,
    state: State<'_, AppState>,
    conn_id: String,
    task_id: String,
    local_path: String,
    remote_path: String,
) -> Result<(), String> {
    let entry = get_conn(&state, &conn_id).await?;
    let cancel = CancellationToken::new();
    state
        .transfer_cancels
        .write()
        .await
        .insert(task_id.clone(), cancel.clone());

    let sem = Arc::clone(&state.transfer_sem);
    let cancels = Arc::clone(&state.transfer_cancels);

    let _ = app.emit(
        "tshell://transfer-progress",
        TransferProgressEvent {
            task_id: task_id.clone(),
            conn_id: conn_id.clone(),
            direction: "upload".to_string(),
            local_path: local_path.clone(),
            remote_path: remote_path.clone(),
            total_bytes: 0,
            transferred_bytes: 0,
            speed_bytes_per_sec: 0.0,
            eta_seconds: None,
            status: "queued".to_string(),
            error: None,
        },
    );

    tokio::spawn(async move {
        let permit = tokio::select! {
            _ = cancel.cancelled() => {
                cancels.write().await.remove(&task_id);
                let _ = app.emit("tshell://transfer-progress", TransferProgressEvent {
                    task_id, conn_id, direction: "upload".to_string(),
                    local_path, remote_path, total_bytes: 0, transferred_bytes: 0,
                    speed_bytes_per_sec: 0.0, eta_seconds: None,
                    status: "cancelled".to_string(), error: None,
                });
                return;
            }
            p = sem.acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return,
            }
        };

        let result: Result<u64, String> = match entry.get_sftp_backend().await {
            SftpBackend::Native(sftp) => {
                let app_p = app.clone();
                let tid = task_id.clone();
                let cid = conn_id.clone();
                let lp = local_path.clone();
                let rp = remote_path.clone();
                sftp_upload_streaming(
                    sftp,
                    std::path::Path::new(&local_path),
                    &remote_path,
                    cancel.clone(),
                    move |transferred, total, speed| {
                        let eta = if speed > 1.0 && total > transferred {
                            Some((total - transferred) as f64 / speed)
                        } else {
                            None
                        };
                        let _ = app_p.emit(
                            "tshell://transfer-progress",
                            TransferProgressEvent {
                                task_id: tid.clone(),
                                conn_id: cid.clone(),
                                direction: "upload".to_string(),
                                local_path: lp.clone(),
                                remote_path: rp.clone(),
                                total_bytes: total,
                                transferred_bytes: transferred,
                                speed_bytes_per_sec: speed,
                                eta_seconds: eta,
                                status: "running".to_string(),
                                error: None,
                            },
                        );
                    },
                )
                .await
                .map_err(|e| e.to_string())
            }
            SftpBackend::Fallback => match tokio::fs::read(&local_path).await {
                Ok(bytes) => {
                    let len = bytes.len() as u64;
                    let cmd = format!("cat > {}", shell_quote(&remote_path));
                    exec_write_stdin(&entry.handle, &cmd, &bytes, 120_000)
                        .await
                        .map(|_| len)
                        .map_err(|e| e.to_string())
                }
                Err(e) => Err(e.to_string()),
            },
        };

        drop(permit);
        cancels.write().await.remove(&task_id);

        match result {
            Ok(total) => {
                let _ = app.emit(
                    "tshell://transfer-progress",
                    TransferProgressEvent {
                        task_id,
                        conn_id,
                        direction: "upload".to_string(),
                        local_path,
                        remote_path,
                        total_bytes: total,
                        transferred_bytes: total,
                        speed_bytes_per_sec: 0.0,
                        eta_seconds: Some(0.0),
                        status: "completed".to_string(),
                        error: None,
                    },
                );
            }
            Err(err_msg) => {
                let is_cancel = err_msg.contains("cancelled") || cancel.is_cancelled();
                let _ = app.emit(
                    "tshell://transfer-progress",
                    TransferProgressEvent {
                        task_id,
                        conn_id,
                        direction: "upload".to_string(),
                        local_path,
                        remote_path,
                        total_bytes: 0,
                        transferred_bytes: 0,
                        speed_bytes_per_sec: 0.0,
                        eta_seconds: None,
                        status: if is_cancel { "cancelled" } else { "failed" }.to_string(),
                        error: if is_cancel { None } else { Some(err_msg) },
                    },
                );
            }
        }
    });

    Ok(())
}

#[tauri::command]
pub async fn transfer_cancel(state: State<'_, AppState>, task_id: String) -> Result<(), String> {
    if let Some(token) = state.transfer_cancels.read().await.get(&task_id) {
        token.cancel();
    }
    Ok(())
}

// ============================================================
// M1 Teleport 状态、节点列表（30s 缓存）、分组、星标与设置
// ============================================================

#[tauri::command]
pub async fn teleport_status(state: State<'_, AppState>) -> Result<TeleportStatusResponse, String> {
    let tsh_path = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        let s = db.get_settings().map_err(|e| e.to_string())?;
        resolve_tsh_path(Some(&s.tsh_path))
    };

    match get_tsh_status(&tsh_path).await {
        Ok(active) => {
            let proxy_host = extract_proxy_host(&active.profile_url, &active.cluster);
            Ok(TeleportStatusResponse {
                logged_in: true,
                active: Some(active),
                proxy_host: Some(proxy_host),
                error: None,
            })
        }
        Err(e) => Ok(TeleportStatusResponse {
            logged_in: false,
            active: None,
            proxy_host: None,
            error: Some(e.to_string()),
        }),
    }
}

#[tauri::command]
pub async fn teleport_login(state: State<'_, AppState>) -> Result<(), String> {
    let (tsh_path, proxy, connector) = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        let s = db.get_settings().map_err(|e| e.to_string())?;
        (
            resolve_tsh_path(Some(&s.tsh_path)),
            s.teleport_proxy,
            s.teleport_connector,
        )
    };
    spawn_tsh_login(&tsh_path, &proxy, &connector).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn nodes_list(
    state: State<'_, AppState>,
    force_refresh: Option<bool>,
) -> Result<NodesListResponse, String> {
    let force = force_refresh.unwrap_or(false);
    let cache_fresh = {
        let guard = state.nodes_last_refresh.lock().map_err(|e| e.to_string())?;
        guard
            .map(|t| t.elapsed() < Duration::from_secs(30))
            .unwrap_or(false)
    };

    if !force && cache_fresh {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        let nodes = db.list_cached_nodes().map_err(|e| e.to_string())?;
        let groups = db.list_groups().map_err(|e| e.to_string())?;
        if !nodes.is_empty() {
            return Ok(NodesListResponse {
                nodes,
                groups,
                new_count: 0,
            });
        }
    }

    let tsh_path = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        let s = db.get_settings().map_err(|e| e.to_string())?;
        resolve_tsh_path(Some(&s.tsh_path))
    };

    let cluster = get_tsh_status(&tsh_path)
        .await
        .map(|s| s.cluster)
        .unwrap_or_else(|_| "default".to_string());

    let fresh_nodes = list_tsh_nodes(&tsh_path).await.map_err(|e| e.to_string())?;

    let (nodes, groups, new_count) = {
        let mut db = state.db.lock().map_err(|e| e.to_string())?;
        let (dtos, new_cnt) = db
            .upsert_tsh_nodes(&cluster, &fresh_nodes)
            .map_err(|e| e.to_string())?;
        let groups = db.list_groups().map_err(|e| e.to_string())?;
        (dtos, groups, new_cnt)
    };

    if let Ok(mut guard) = state.nodes_last_refresh.lock() {
        *guard = Some(Instant::now());
    }

    Ok(NodesListResponse {
        nodes,
        groups,
        new_count,
    })
}

#[tauri::command]
pub fn nodes_toggle_star(
    state: State<'_, AppState>,
    node_id: String,
    starred: bool,
) -> Result<(), String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.toggle_star(&node_id, starred).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn nodes_set_group(
    state: State<'_, AppState>,
    node_id: String,
    group_id: Option<String>,
) -> Result<(), String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.set_node_group(&node_id, group_id.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn nodes_set_last_login(
    state: State<'_, AppState>,
    node_id: String,
    login: String,
) -> Result<(), String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.set_last_login(&node_id, &login)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn groups_create(state: State<'_, AppState>, name: String) -> Result<NodeGroup, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.create_group(&name).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn groups_delete(state: State<'_, AppState>, group_id: String) -> Result<(), String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.delete_group(&group_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn settings_get(state: State<'_, AppState>) -> Result<AppSettings, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.get_settings().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn settings_save(
    state: State<'_, AppState>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.save_settings(&settings).map_err(|e| e.to_string())?;
    Ok(settings)
}

// ============================================================
// M3 快捷命令 Commands
// ============================================================

#[tauri::command]
pub fn cmds_list(state: State<'_, AppState>) -> Result<CmdsBundle, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmds_list().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmd_category_upsert(
    state: State<'_, AppState>,
    id: Option<String>,
    name: String,
) -> Result<CmdCategory, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmd_category_upsert(id.as_deref(), &name)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmd_category_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmd_category_delete(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmd_category_reorder(
    state: State<'_, AppState>,
    ordered_ids: Vec<String>,
) -> Result<(), String> {
    let mut db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmd_category_reorder(&ordered_ids)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmd_item_upsert(
    state: State<'_, AppState>,
    id: Option<String>,
    category_id: String,
    name: String,
    content: String,
    auto_enter: bool,
    confirm: bool,
) -> Result<CmdItem, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmd_item_upsert(id.as_deref(), &category_id, &name, &content, auto_enter, confirm)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmd_item_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmd_item_delete(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmd_item_reorder(
    state: State<'_, AppState>,
    category_id: String,
    ordered_ids: Vec<String>,
) -> Result<(), String> {
    let mut db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmd_item_reorder(&category_id, &ordered_ids)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmds_export(state: State<'_, AppState>) -> Result<String, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    let bundle = db.cmds_list().map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cmds_import(
    state: State<'_, AppState>,
    json: String,
    mode: String,
) -> Result<CmdsBundle, String> {
    let bundle: CmdsBundle =
        serde_json::from_str(&json).map_err(|e| format!("JSON 格式错误: {e}"))?;
    let replace = mode == "replace";
    let mut db = state.db.lock().map_err(|e| e.to_string())?;
    db.cmds_import(bundle, replace).map_err(|e| e.to_string())
}
