use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use russh::client;
use russh::ChannelMsg;
use russh_sftp::client::fs::Metadata;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::ssh::{exec_command, AnySshHandler};

pub const MAX_EDITOR_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
pub const STREAM_CHUNK_SIZE: usize = 64 * 1024; // 64 KiB

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    /// "dir" | "file" | "symlink" | "other"
    pub kind: String,
    /// For symlinks, whether the resolved target is a directory
    pub link_is_dir: bool,
    pub size: u64,
    pub mtime_ms: u64,
    pub permissions: String,
    pub mode_octal: String,
    pub owner: String,
    pub group: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpListResult {
    pub entries: Vec<FileEntry>,
    /// "sftp" | "fallback"
    pub mode: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpReadResult {
    pub data: Vec<u8>,
    pub eof: bool,
}

#[derive(Debug, Clone, Default)]
pub struct IdMaps {
    pub users: HashMap<u32, String>,
    pub groups: HashMap<u32, String>,
}

pub enum SftpBackend {
    Native(Arc<SftpSession>),
    Fallback,
}

pub fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub fn join_remote_path(dir: &str, name: &str) -> String {
    let d = dir.trim_end_matches('/');
    if d.is_empty() {
        format!("/{name}")
    } else {
        format!("{d}/{name}")
    }
}

pub fn format_unix_mode(mode: u32, kind_char: char) -> (String, String) {
    let mut perms = String::with_capacity(10);
    perms.push(kind_char);
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (mask, ch) in bits {
        perms.push(if mode & mask != 0 { ch } else { '-' });
    }
    let octal = format!("{:03o}", mode & 0o777);
    (perms, octal)
}

pub fn perms_str_to_octal(perms: &str) -> String {
    let chars: Vec<char> = perms.chars().collect();
    if chars.len() < 10 {
        return "000".to_string();
    }
    let triad = |r: char, w: char, x: char| -> u32 {
        (if r == 'r' { 4 } else { 0 })
            + (if w == 'w' { 2 } else { 0 })
            + (if x == 'x' || x == 's' || x == 't' { 1 } else { 0 })
    };
    let u = triad(chars[1], chars[2], chars[3]);
    let g = triad(chars[4], chars[5], chars[6]);
    let o = triad(chars[7], chars[8], chars[9]);
    format!("{u}{g}{o}")
}

pub fn parse_getent_maps(raw: &str) -> IdMaps {
    let mut maps = IdMaps::default();
    let mut parts = raw.split("\n---\n");
    if let Some(passwd) = parts.next() {
        for line in passwd.lines() {
            let cols: Vec<&str> = line.split(':').collect();
            if cols.len() >= 3 {
                if let Ok(uid) = cols[2].parse::<u32>() {
                    maps.users.insert(uid, cols[0].to_string());
                }
            }
        }
    }
    if let Some(group) = parts.next() {
        for line in group.lines() {
            let cols: Vec<&str> = line.split(':').collect();
            if cols.len() >= 3 {
                if let Ok(gid) = cols[2].parse::<u32>() {
                    maps.groups.insert(gid, cols[0].to_string());
                }
            }
        }
    }
    maps
}

pub async fn fetch_id_maps(handle: &client::Handle<AnySshHandler>) -> IdMaps {
    match exec_command(
        handle,
        "getent passwd 2>/dev/null || cat /etc/passwd 2>/dev/null; echo ---; getent group 2>/dev/null || cat /etc/group 2>/dev/null",
        5000,
    )
    .await
    {
        Ok((stdout, _, _, _)) => parse_getent_maps(&stdout),
        Err(_) => IdMaps::default(),
    }
}

pub async fn open_sftp_backend(handle: &client::Handle<AnySshHandler>) -> SftpBackend {
    let res: Result<SftpSession> = async {
        let ch = handle
            .channel_open_session()
            .await
            .context("open sftp channel")?;
        ch.request_subsystem(true, "sftp")
            .await
            .context("request sftp subsystem")?;
        let sftp = SftpSession::new(ch.into_stream())
            .await
            .context("init sftp session")?;
        Ok(sftp)
    }
    .await;

    match res {
        Ok(session) => SftpBackend::Native(Arc::new(session)),
        Err(e) => {
            tracing::warn!("SFTP subsystem unavailable ({e}), switching to exec fallback mode");
            SftpBackend::Fallback
        }
    }
}

fn metadata_to_entry(
    name: String,
    full_path: String,
    meta: &Metadata,
    id_maps: &IdMaps,
    link_is_dir: bool,
) -> FileEntry {
    let raw_mode = meta.permissions.unwrap_or(0);
    let ft = raw_mode & 0o170000;
    let (kind, kind_char) = match ft {
        0o040000 => ("dir", 'd'),
        0o100000 => ("file", '-'),
        0o120000 => ("symlink", 'l'),
        _ => {
            if meta.is_dir() {
                ("dir", 'd')
            } else if meta.is_symlink() {
                ("symlink", 'l')
            } else if meta.is_regular() {
                ("file", '-')
            } else {
                ("other", '?')
            }
        }
    };

    let (permissions, mode_octal) = format_unix_mode(raw_mode, kind_char);
    let owner = meta
        .user
        .clone()
        .or_else(|| {
            meta.uid
                .map(|u| id_maps.users.get(&u).cloned().unwrap_or_else(|| u.to_string()))
        })
        .unwrap_or_else(|| "-".to_string());
    let group = meta
        .group
        .clone()
        .or_else(|| {
            meta.gid
                .map(|g| id_maps.groups.get(&g).cloned().unwrap_or_else(|| g.to_string()))
        })
        .unwrap_or_else(|| "-".to_string());

    FileEntry {
        name,
        path: full_path,
        kind: kind.to_string(),
        link_is_dir,
        size: meta.size.unwrap_or(0),
        mtime_ms: meta.mtime.unwrap_or(0) as u64 * 1000,
        permissions,
        mode_octal,
        owner,
        group,
    }
}

pub async fn sftp_list_native(
    sftp: &SftpSession,
    dir_path: &str,
    id_maps: &IdMaps,
) -> Result<Vec<FileEntry>> {
    let rd = sftp.read_dir(dir_path).await.context("sftp read_dir")?;
    let mut entries = Vec::new();
    for item in rd {
        let name = item.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let full_path = join_remote_path(dir_path, &name);
        let meta = item.metadata();
        let mut link_is_dir = false;
        if meta.is_symlink() {
            if let Ok(target_meta) = sftp.metadata(&full_path).await {
                link_is_dir = target_meta.is_dir();
            }
        }
        entries.push(metadata_to_entry(name, full_path, &meta, id_maps, link_is_dir));
    }
    Ok(entries)
}

pub async fn sftp_stat_native(
    sftp: &SftpSession,
    path: &str,
    id_maps: &IdMaps,
) -> Result<FileEntry> {
    let lmeta = sftp.symlink_metadata(path).await.context("sftp lstat")?;
    let mut link_is_dir = false;
    if lmeta.is_symlink() {
        if let Ok(tmeta) = sftp.metadata(path).await {
            link_is_dir = tmeta.is_dir();
        }
    }
    let name = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .to_string();
    Ok(metadata_to_entry(
        name,
        path.to_string(),
        &lmeta,
        id_maps,
        link_is_dir,
    ))
}

pub async fn sftp_remove_native(sftp: &SftpSession, path: &str, recursive: bool) -> Result<()> {
    let meta = sftp.symlink_metadata(path).await.context("stat before remove")?;
    if !meta.is_dir() {
        sftp.remove_file(path).await.context("sftp remove_file")?;
        return Ok(());
    }
    if !recursive {
        sftp.remove_dir(path).await.context("sftp remove_dir")?;
        return Ok(());
    }

    // Iterative post-order traversal for recursive removal
    let mut stack = vec![(path.to_string(), false)];
    while let Some((cur, visited)) = stack.pop() {
        if visited {
            sftp.remove_dir(&cur).await.context("sftp remove_dir")?;
            continue;
        }
        stack.push((cur.clone(), true));
        let rd = sftp.read_dir(&cur).await.context("sftp read_dir for remove")?;
        for item in rd {
            let name = item.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let child = join_remote_path(&cur, &name);
            let cmeta = item.metadata();
            if cmeta.is_dir() && !cmeta.is_symlink() {
                stack.push((child, false));
            } else {
                sftp.remove_file(&child).await.context("sftp remove child")?;
            }
        }
    }
    Ok(())
}

pub async fn sftp_chmod_native(sftp: &SftpSession, path: &str, mode_octal: &str) -> Result<()> {
    let mode = u32::from_str_radix(mode_octal.trim(), 8)
        .with_context(|| format!("invalid octal mode '{mode_octal}'"))?;
    let attrs = FileAttributes {
        permissions: Some(mode & 0o7777),
        ..Default::default()
    };
    sftp.set_metadata(path, attrs)
        .await
        .context("sftp set_metadata chmod")?;
    Ok(())
}

pub async fn sftp_read_range_native(
    sftp: &SftpSession,
    path: &str,
    offset: u64,
    len: u64,
) -> Result<SftpReadResult> {
    let meta = sftp.metadata(path).await.context("stat file before read")?;
    if meta.size.unwrap_or(0) > MAX_EDITOR_BYTES && offset == 0 && len >= MAX_EDITOR_BYTES {
        return Err(anyhow!("文件超过 2MB 编辑器限制"));
    }
    let capped = len.min(MAX_EDITOR_BYTES) as usize;
    let mut file = sftp.open(path).await.context("sftp open for read")?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset)).await?;
    }
    let mut out = Vec::with_capacity(capped.min(65536));
    let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
    let mut eof = false;
    while out.len() < capped {
        let want = (capped - out.len()).min(buf.len());
        let n = file.read(&mut buf[..want]).await?;
        if n == 0 {
            eof = true;
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    let _ = file.close().await;
    Ok(SftpReadResult { data: out, eof })
}

pub async fn sftp_write_range_native(
    sftp: &SftpSession,
    path: &str,
    offset: u64,
    data: &[u8],
    truncate: bool,
) -> Result<usize> {
    if data.len() as u64 > MAX_EDITOR_BYTES {
        return Err(anyhow!("写入内容超过 2MB 限制"));
    }
    let flags = if truncate {
        OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE
    } else {
        OpenFlags::CREATE | OpenFlags::WRITE
    };
    let mut file = sftp
        .open_with_flags(path, flags)
        .await
        .context("sftp open for write")?;
    if offset > 0 && !truncate {
        file.seek(SeekFrom::Start(offset)).await?;
    }
    file.write_all(data).await?;
    file.flush().await?;
    let _ = file.close().await;
    Ok(data.len())
}

pub async fn sftp_download_streaming<F>(
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &Path,
    cancel: CancellationToken,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, u64, f64),
{
    let meta = sftp.metadata(remote_path).await.context("stat remote file")?;
    let total = meta.size.unwrap_or(0);

    if let Some(parent) = local_path.parent() {
        tokio::fs::create_dir_all(parent).await.ok();
    }

    let mut remote_file = sftp.open(remote_path).await.context("open remote file")?;
    let mut local_file = tokio::fs::File::create(local_path)
        .await
        .context("create local file")?;

    let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
    let mut transferred: u64 = 0;
    let start = Instant::now();
    let mut last_emit = Instant::now();
    let mut last_emit_bytes: u64 = 0;

    let res: Result<()> = async {
        loop {
            if cancel.is_cancelled() {
                return Err(anyhow!("cancelled"));
            }
            let n = tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("cancelled")),
                r = remote_file.read(&mut buf) => r?,
            };
            if n == 0 {
                break;
            }
            local_file.write_all(&buf[..n]).await?;
            transferred += n as u64;

            if last_emit.elapsed() >= Duration::from_millis(200)
                || transferred.saturating_sub(last_emit_bytes) >= 1024 * 1024
            {
                let speed = transferred as f64 / start.elapsed().as_secs_f64().max(0.001);
                on_progress(transferred, total, speed);
                last_emit = Instant::now();
                last_emit_bytes = transferred;
            }
        }
        local_file.flush().await?;
        Ok(())
    }
    .await;

    let _ = remote_file.close().await;
    drop(local_file);

    if let Err(e) = res {
        let _ = tokio::fs::remove_file(local_path).await;
        return Err(e);
    }

    let speed = transferred as f64 / start.elapsed().as_secs_f64().max(0.001);
    on_progress(transferred, total, speed);
    Ok(transferred)
}

pub async fn sftp_upload_streaming<F>(
    sftp: &SftpSession,
    local_path: &Path,
    remote_path: &str,
    cancel: CancellationToken,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, u64, f64),
{
    let lmeta = tokio::fs::metadata(local_path)
        .await
        .context("stat local file")?;
    let total = lmeta.len();

    let mut local_file = tokio::fs::File::open(local_path)
        .await
        .context("open local file")?;
    let mut remote_file = sftp
        .create(remote_path)
        .await
        .context("create remote file")?;

    let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
    let mut transferred: u64 = 0;
    let start = Instant::now();
    let mut last_emit = Instant::now();
    let mut last_emit_bytes: u64 = 0;

    let res: Result<()> = async {
        loop {
            if cancel.is_cancelled() {
                return Err(anyhow!("cancelled"));
            }
            let n = local_file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("cancelled")),
                r = remote_file.write_all(&buf[..n]) => r?,
            };
            transferred += n as u64;

            if last_emit.elapsed() >= Duration::from_millis(200)
                || transferred.saturating_sub(last_emit_bytes) >= 1024 * 1024
            {
                let speed = transferred as f64 / start.elapsed().as_secs_f64().max(0.001);
                on_progress(transferred, total, speed);
                last_emit = Instant::now();
                last_emit_bytes = transferred;
            }
        }
        remote_file.flush().await?;
        Ok(())
    }
    .await;

    let _ = remote_file.close().await;

    if let Err(e) = res {
        let _ = sftp.remove_file(remote_path).await;
        return Err(e);
    }

    let speed = transferred as f64 / start.elapsed().as_secs_f64().max(0.001);
    on_progress(transferred, total, speed);
    Ok(transferred)
}

// ============================================================
// Exec Fallback Mode（当远端禁用 SFTP 子系统时自动降级）
// ============================================================

pub fn parse_ls_fallback(raw: &str, dir_path: &str) -> Vec<FileEntry> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("total ") {
            continue;
        }
        // Format: drwxr-xr-x 2 root root 4096 1700000000 filename [-> target]
        let mut parts = trimmed.splitn(7, char::is_whitespace);
        let Some(perms) = parts.next() else { continue };
        if perms.len() < 10 {
            continue;
        }
        let rest_after_perms = trimmed[perms.len()..].trim_start();
        let tokens: Vec<&str> = rest_after_perms.split_whitespace().collect();
        if tokens.len() < 6 {
            continue;
        }
        // tokens: [0]=links, [1]=owner, [2]=group, [3]=size, [4]=epoch_secs, [5..]=name
        let owner = tokens[1].to_string();
        let group = tokens[2].to_string();
        let size = tokens[3].parse::<u64>().unwrap_or(0);
        let mtime_secs = tokens[4].parse::<u64>().unwrap_or(0);

        // Preserve spaces in filename by locating tokens[4] in rest_after_perms
        let name_part = find_name_after_epoch(rest_after_perms, tokens[4]);
        let name = if perms.starts_with('l') {
            name_part
                .split(" -> ")
                .next()
                .unwrap_or(name_part)
                .to_string()
        } else {
            name_part.to_string()
        };
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }

        let kind = match perms.chars().next().unwrap_or('?') {
            'd' => "dir",
            '-' => "file",
            'l' => "symlink",
            _ => "other",
        };
        let mode_octal = perms_str_to_octal(perms);
        out.push(FileEntry {
            path: join_remote_path(dir_path, &name),
            name,
            kind: kind.to_string(),
            link_is_dir: false,
            size,
            mtime_ms: mtime_secs * 1000,
            permissions: perms.to_string(),
            mode_octal,
            owner,
            group,
        });
    }
    out
}

fn find_name_after_epoch<'a>(line: &'a str, epoch_token: &str) -> &'a str {
    let mut idx = 0;
    let bytes = line.as_bytes();
    for field_idx in 0..5 {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if field_idx == 4 && &line[start..idx] == epoch_token {
            while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            return &line[idx..];
        }
    }
    ""
}

pub async fn exec_raw_stdout(
    handle: &client::Handle<AnySshHandler>,
    cmd: &str,
    timeout_ms: u64,
) -> Result<Vec<u8>> {
    let res = timeout(Duration::from_millis(timeout_ms), async {
        let mut ch = handle.channel_open_session().await?;
        ch.exec(true, cmd).await?;
        let mut out = Vec::new();
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => out.extend_from_slice(&data),
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok::<_, anyhow::Error>(out)
    })
    .await;
    match res {
        Ok(Ok(b)) => Ok(b),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(anyhow!("fallback exec timed out")),
    }
}

pub async fn exec_write_stdin(
    handle: &client::Handle<AnySshHandler>,
    cmd: &str,
    data: &[u8],
    timeout_ms: u64,
) -> Result<()> {
    let res = timeout(Duration::from_millis(timeout_ms), async {
        let mut ch = handle.channel_open_session().await?;
        ch.exec(true, cmd).await?;
        for chunk in data.chunks(STREAM_CHUNK_SIZE) {
            ch.data(chunk).await?;
        }
        ch.eof().await?;
        while let Some(msg) = ch.wait().await {
            if matches!(msg, ChannelMsg::Close) {
                break;
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    match res {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(anyhow!("fallback write timed out")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_unix_mode_and_shell_quote() {
        assert_eq!(
            format_unix_mode(0o040755, 'd'),
            ("drwxr-xr-x".to_string(), "755".to_string())
        );
        assert_eq!(
            format_unix_mode(0o100644, '-'),
            ("-rw-r--r--".to_string(), "644".to_string())
        );
        assert_eq!(shell_quote("/tmp/a'b c"), "'/tmp/a'\\''b c'");
    }

    #[test]
    fn test_parse_getent_maps() {
        let raw = "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/bash\n---\nroot:x:0:\nalice:x:1000:\n";
        let maps = parse_getent_maps(raw);
        assert_eq!(maps.users.get(&0).map(String::as_str), Some("root"));
        assert_eq!(maps.users.get(&1000).map(String::as_str), Some("alice"));
        assert_eq!(maps.groups.get(&1000).map(String::as_str), Some("alice"));
    }

    #[test]
    fn test_parse_ls_fallback() {
        let raw = "total 12\ndrwxr-xr-x 2 root root 4096 1700000000 .\ndrwxr-xr-x 3 root root 4096 1700000000 ..\n-rw-r--r-- 1 root root 1024 1700000100 my file.txt\nlrwxrwxrwx 1 root root 12 1700000200 link1 -> /etc/hosts\n";
        let entries = parse_ls_fallback(raw, "/root");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "my file.txt");
        assert_eq!(entries[0].path, "/root/my file.txt");
        assert_eq!(entries[0].mode_octal, "644");
        assert_eq!(entries[0].size, 1024);
        assert_eq!(entries[1].name, "link1");
        assert_eq!(entries[1].kind, "symlink");
    }
}
