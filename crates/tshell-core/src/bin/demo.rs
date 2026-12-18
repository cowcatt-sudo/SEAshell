use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use russh::keys::PrivateKeyWithHashAlg;
use russh::ChannelMsg;
use russh_sftp::client::SftpSession;
use tokio::time::timeout;

use tshell_core::sftp::{
    sftp_download_streaming, sftp_remove_native, sftp_upload_streaming,
};
use tshell_core::teleport::cert::{
    build_expected_principals, load_cluster_ca_keys, load_user_cert_and_key,
};
use tshell_core::tokio_util::sync::CancellationToken;
use tshell_core::teleport::stream::spawn_tsh_proxy_ssh;
use tshell_core::teleport::{
    default_tsh_dir, extract_proxy_host, get_tsh_status, resolve_tsh_path, teleport_russh_config,
    TeleportSshHandler,
};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            std::env::var("RUST_LOG")
                .unwrap_or_else(|_| "demo=info,tshell_core=info,russh=warn".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let mut hostname = String::new();
    let mut login_override = None;
    let mut cluster_override = None;
    let mut proxy_override = None;
    let mut tsh_override = None;
    let mut extra_principals = Vec::new();
    let mut run_sftp_test = false;
    let mut idle_test_secs: Option<u64> = None;

    while let Some(arg) = args.next() {
        if let Some(v) = arg.strip_prefix("--login=") {
            login_override = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("--cluster=") {
            cluster_override = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("--proxy=") {
            proxy_override = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("--tsh=") {
            tsh_override = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("--principal=") {
            extra_principals.push(v.to_string());
        } else if arg == "--sftp-test" {
            run_sftp_test = true;
        } else if let Some(v) = arg.strip_prefix("--idle-test=") {
            idle_test_secs = v.parse::<u64>().ok();
        } else if !arg.starts_with('-') && hostname.is_empty() {
            hostname = arg;
        }
    }

    if hostname.is_empty() {
        eprintln!(
            "用法: cargo run -p tshell-core --bin demo -- <hostname> [--login=root] [--cluster=...] [--principal=...]"
        );
        std::process::exit(2);
    }

    let total_start = Instant::now();
    let tsh_path = resolve_tsh_path(tsh_override.as_deref());
    eprintln!("[0] tsh binary: {tsh_path}");

    // Step 0: tsh status
    let t0 = Instant::now();
    let status = get_tsh_status(&tsh_path).await?;
    let cluster = cluster_override.unwrap_or_else(|| status.cluster.clone());
    let proxy_host =
        proxy_override.unwrap_or_else(|| extract_proxy_host(&status.profile_url, &cluster));
    let login = login_override.unwrap_or_else(|| {
        if status.logins.iter().any(|l| l == "root") {
            "root".to_string()
        } else {
            status
                .logins
                .first()
                .cloned()
                .unwrap_or_else(|| "root".to_string())
        }
    });
    eprintln!(
        "[0] tsh status OK ({} ms) | user={} cluster={} proxy={} profile_url={} login={} valid_until={}",
        t0.elapsed().as_millis(),
        status.username,
        cluster,
        proxy_host,
        status.profile_url,
        login,
        status.valid_until
    );

    // Step 1: 读取 ~/.tsh 证书与集群 CA (仅 known_hosts)
    let t1 = Instant::now();
    let tsh_dir = default_tsh_dir()?;
    let (private_key, user_cert) =
        load_user_cert_and_key(&tsh_dir, &proxy_host, &status.username, &cluster)?;
    let ca_keys = load_cluster_ca_keys(&tsh_dir, &cluster)?;
    eprintln!(
        "[1] 读取 ~/.tsh 证书与 CA OK ({} ms) | ca_count={}",
        t1.elapsed().as_millis(),
        ca_keys.len()
    );

    // Step 2: spawn `tsh proxy ssh` (:3022) + russh::client::connect_stream + 10s 握手保护 + 证书认证
    let t2 = Instant::now();
    let mut spawned = spawn_tsh_proxy_ssh(&tsh_path, &cluster, &login, &hostname)
        .context("failed to spawn tsh proxy ssh")?;

    let handler = TeleportSshHandler {
        ca_keys,
        expected_principals: build_expected_principals(&hostname, &cluster, &extra_principals),
    };

    let config = teleport_russh_config();

    let connect_res = timeout(
        Duration::from_secs(10),
        russh::client::connect_stream(config, spawned.stream, handler),
    )
    .await;

    let mut session = match connect_res {
        Ok(Ok(handle)) => handle,
        Ok(Err(e)) => {
            let _ = spawned.child.kill().await;
            let stderr_text = spawned.stderr_log.lock().unwrap().clone();
            let err_str = e.to_string();
            if err_str.contains("No common Key algorithm") && err_str.contains("-cert-v01") {
                return Err(anyhow!(
                    "节点只提供证书型主机密钥，客户端未宣告证书算法: {err_str}"
                ));
            }
            return Err(anyhow!(
                "russh 握手失败: {err_str} (tsh stderr: {})",
                stderr_text.trim()
            ));
        }
        Err(_) => {
            let _ = spawned.child.kill().await;
            let preview = spawned.initial_stdout.lock().unwrap().clone();
            let stderr_text = spawned.stderr_log.lock().unwrap().clone();
            tracing::error!(
                stdout_first_512_utf8 = %String::from_utf8_lossy(&preview),
                stderr = %stderr_text.trim(),
                "10s 内未完成 KEX，已终止 tsh 子进程"
            );
            return Err(anyhow!("tsh 输出异常（10 秒内未完成 SSH KEX 握手）"));
        }
    };

    let best_hash = session.best_supported_rsa_hash().await?.flatten();
    let auth_res = session
        .authenticate_openssh_cert(
            &login,
            PrivateKeyWithHashAlg::new(Arc::new(private_key), best_hash),
            user_cert,
        )
        .await?;

    if !auth_res.success() {
        let _ = spawned.child.kill().await;
        return Err(anyhow!(
            "当前用户 ({login}) 无权登录此节点，请切换登录用户 (authenticate_openssh_cert rejected)"
        ));
    }
    eprintln!(
        "[2] tsh proxy ssh 握手 + CA 校验 + 证书认证 OK ({} ms)",
        t2.elapsed().as_millis()
    );

    // Step 3: 复用同一连接 exec `uname -a`
    let t3 = Instant::now();
    let mut exec_ch = session.channel_open_session().await?;
    exec_ch.exec(true, "uname -a").await?;
    let mut uname_out = Vec::new();
    let mut exit_code = None;
    while let Some(msg) = exec_ch.wait().await {
        match msg {
            ChannelMsg::Data { data } => uname_out.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => exit_code = Some(exit_status),
            ChannelMsg::Eof | ChannelMsg::Close => break,
            _ => {}
        }
    }
    eprintln!(
        "[3] exec uname -a OK ({} ms, exit={:?})",
        t3.elapsed().as_millis(),
        exit_code
    );
    println!("[uname -a] {}", String::from_utf8_lossy(&uname_out).trim());

    // Step 4: 复用同一连接开 SFTP 列 `/root`
    let t4 = Instant::now();
    let sftp_ch = session.channel_open_session().await?;
    sftp_ch.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(sftp_ch.into_stream()).await?;
    let entries = sftp.read_dir("/root").await?;
    let mut list: Vec<_> = entries.collect();
    list.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    eprintln!(
        "[4] sftp read_dir /root OK ({} ms, total={} entries)",
        t4.elapsed().as_millis(),
        list.len()
    );
    use std::io::Write as _;
    let _ = std::io::stderr().flush();
    for entry in list.iter().take(20) {
        let meta = entry.metadata();
        eprintln!("  {:>10}  {}", meta.size.unwrap_or(0), entry.file_name());
    }

    if run_sftp_test {
        let t5 = Instant::now();
        let tmp_dir = std::env::temp_dir();
        let local_src = tmp_dir.join("seashell_sftp_1mb_src.bin");
        let local_dst = tmp_dir.join("seashell_sftp_1mb_dst.bin");
        let remote_tmp = "/tmp/seashell_sftp_1mb_test.bin";

        // Generate deterministic 1 MiB payload
        let mut payload = vec![0u8; 1024 * 1024];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = ((i * 31 + 17) & 0xff) as u8;
        }
        tokio::fs::write(&local_src, &payload).await?;

        let up_bytes = sftp_upload_streaming(
            &sftp,
            &local_src,
            remote_tmp,
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await?;

        // Check remote md5sum via exec
        let mut md5_ch = session.channel_open_session().await?;
        md5_ch.exec(true, format!("md5sum {remote_tmp}")).await?;
        let mut remote_md5_out = Vec::new();
        while let Some(msg) = md5_ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => remote_md5_out.extend_from_slice(&data),
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        let remote_md5 = String::from_utf8_lossy(&remote_md5_out)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();

        let down_bytes = sftp_download_streaming(
            &sftp,
            remote_tmp,
            &local_dst,
            CancellationToken::new(),
            |_, _, _| {},
        )
        .await?;

        sftp_remove_native(&sftp, remote_tmp, false).await?;

        let downloaded = tokio::fs::read(&local_dst).await?;
        let exact_match = downloaded == payload;
        let _ = tokio::fs::remove_file(&local_src).await;
        let _ = tokio::fs::remove_file(&local_dst).await;

        eprintln!(
            "[5] SFTP 1MB test OK ({} ms) | up={}B down={}B remote_md5={} byte_equal={}",
            t5.elapsed().as_millis(),
            up_bytes,
            down_bytes,
            remote_md5,
            exact_match
        );
        if !exact_match {
            return Err(anyhow!("downloaded 1MB file did not match source bytes!"));
        }
    }

    if let Some(secs) = idle_test_secs {
        let sh = session.channel_open_session().await?;
        sh.request_pty(false, "xterm-256color", 80, 24, 0, 0, &[]).await?;
        sh.request_shell(false).await?;
        eprintln!("[idle] shell + sftp opened, monitoring for {secs}s ...");
        let start = Instant::now();
        while start.elapsed().as_secs() < secs {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let closed = session.is_closed();
            let child_exit = spawned.child.try_wait()?;
            let stderr_now = spawned.stderr_log.lock().unwrap().clone();
            if closed || child_exit.is_some() {
                eprintln!(
                    "[idle] DROPPED at {}s | handle_closed={} child_exit={:?} tsh_stderr={:?}",
                    start.elapsed().as_secs(),
                    closed,
                    child_exit,
                    stderr_now.trim()
                );
                break;
            }
            if start.elapsed().as_secs() % 30 < 5 {
                eprintln!("[idle] alive at {}s | stderr_len={}", start.elapsed().as_secs(), stderr_now.len());
            }
        }
        let _ = sh.eof().await;
        let _ = sh.close().await;
    }

    let _ = sftp.close().await;
    let _ = session
        .disconnect(russh::Disconnect::ByApplication, "demo finished", "en")
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = spawned.child.kill().await;
    eprintln!("[done] 总耗时 {} ms", total_start.elapsed().as_millis());
    Ok(())
}
