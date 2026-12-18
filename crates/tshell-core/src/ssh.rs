use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use russh::client;
use russh::keys::ssh_key::{HashAlg, PrivateKey};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;
use tokio::process::Child;
use tokio::time::timeout;

use crate::teleport::cert::{
    build_expected_principals, load_cluster_ca_keys, load_user_cert_and_key,
};
use crate::teleport::stream::spawn_tsh_proxy_ssh;
use crate::teleport::{
    default_tsh_dir, direct_russh_config, resolve_tsh_path, teleport_russh_config,
    TeleportSshHandler,
};

/// Direct (non-Teleport) SSH handler with TOFU fingerprint capture.
pub struct DirectSshHandler {
    pub accepted_fingerprint: Option<String>,
    pub observed_fingerprint: Arc<Mutex<Option<String>>>,
}

impl client::Handler for DirectSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => {
                key.fingerprint(HashAlg::Sha256).to_string()
            }
            PublicKeyOrCertificate::Certificate(cert) => {
                cert.public_key().fingerprint(HashAlg::Sha256).to_string()
            }
        };
        if let Ok(mut guard) = self.observed_fingerprint.lock() {
            *guard = Some(fp.clone());
        }
        match &self.accepted_fingerprint {
            Some(expected) => Ok(expected == &fp),
            None => Ok(false),
        }
    }
}

/// Unified client handler so Teleport and Direct connections share one `client::Handle<AnySshHandler>`.
pub enum AnySshHandler {
    Teleport(TeleportSshHandler),
    Direct(DirectSshHandler),
}

impl client::Handler for AnySshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        match self {
            AnySshHandler::Teleport(h) => h.check_server_key(server_public_key).await,
            AnySshHandler::Direct(h) => h.check_server_key(server_public_key).await,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ConnectErrorKind {
    AccessDenied,
    CertExpired,
    HostKeyRejected,
    TshAbnormal,
    Network,
}

#[derive(Debug)]
pub struct ConnectError {
    pub kind: ConnectErrorKind,
    pub message: String,
    pub observed_fingerprint: Option<String>,
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ConnectError {}

pub struct EstablishedConn {
    pub handle: client::Handle<AnySshHandler>,
    pub tsh_child: Option<Child>,
    pub tsh_stderr: Option<Arc<Mutex<String>>>,
    pub host_fingerprint: Option<String>,
}

pub async fn connect_teleport(
    tsh_path_opt: Option<&str>,
    cluster: &str,
    proxy_host: &str,
    teleport_user: &str,
    login: &str,
    hostname: &str,
    extra_principals: &[String],
) -> std::result::Result<EstablishedConn, ConnectError> {
    let tsh_path = resolve_tsh_path(tsh_path_opt);
    let tsh_dir = default_tsh_dir().map_err(|e| ConnectError {
        kind: ConnectErrorKind::Network,
        message: e.to_string(),
        observed_fingerprint: None,
    })?;

    let (private_key, user_cert) =
        load_user_cert_and_key(&tsh_dir, proxy_host, teleport_user, cluster).map_err(|e| {
            ConnectError {
                kind: ConnectErrorKind::CertExpired,
                message: format!("加载 Teleport 证书失败: {e}"),
                observed_fingerprint: None,
            }
        })?;

    // Check user certificate validity period up front so expired certs immediately report CertExpired
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if now_unix >= user_cert.valid_before() {
        return Err(ConnectError {
            kind: ConnectErrorKind::CertExpired,
            message: "Teleport 证书已过期，请点击顶部状态栏续期登录后重试".to_string(),
            observed_fingerprint: None,
        });
    }

    let ca_keys = load_cluster_ca_keys(&tsh_dir, cluster).map_err(|e| ConnectError {
        kind: ConnectErrorKind::HostKeyRejected,
        message: format!("加载集群 CA 失败: {e}"),
        observed_fingerprint: None,
    })?;

    let mut spawned =
        spawn_tsh_proxy_ssh(&tsh_path, cluster, login, hostname).map_err(|e| ConnectError {
            kind: ConnectErrorKind::TshAbnormal,
            message: format!("启动 tsh proxy ssh 失败: {e}"),
            observed_fingerprint: None,
        })?;

    let handler = AnySshHandler::Teleport(TeleportSshHandler {
        ca_keys,
        expected_principals: build_expected_principals(hostname, cluster, extra_principals),
    });

    let config = teleport_russh_config();
    let connect_res = timeout(
        Duration::from_secs(10),
        client::connect_stream(config, spawned.stream, handler),
    )
    .await;

    let mut handle = match connect_res {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            let _ = spawned.child.kill().await;
            let stderr_text = spawned.stderr_log.lock().unwrap().clone();
            let err_str = e.to_string();
            let kind = if matches!(e, russh::Error::UnknownKey) {
                ConnectErrorKind::HostKeyRejected
            } else {
                ConnectErrorKind::Network
            };
            return Err(ConnectError {
                kind,
                message: format!("SSH 握手失败: {err_str} {}", stderr_text.trim()),
                observed_fingerprint: None,
            });
        }
        Err(_) => {
            let _ = spawned.child.kill().await;
            let preview = spawned.initial_stdout.lock().unwrap().clone();
            let stderr_text = spawned.stderr_log.lock().unwrap().clone();
            tracing::error!(
                stdout_first_512 = %String::from_utf8_lossy(&preview),
                stderr = %stderr_text.trim(),
                "10s 内未完成 SSH KEX，判定 tsh 输出异常"
            );
            return Err(ConnectError {
                kind: ConnectErrorKind::TshAbnormal,
                message: "tsh 输出异常（10 秒内未完成 SSH 握手）".to_string(),
                observed_fingerprint: None,
            });
        }
    };

    let best_hash = handle
        .best_supported_rsa_hash()
        .await
        .map_err(|e| ConnectError {
            kind: ConnectErrorKind::Network,
            message: e.to_string(),
            observed_fingerprint: None,
        })?
        .flatten();

    let auth_res = handle
        .authenticate_openssh_cert(
            login,
            PrivateKeyWithHashAlg::new(Arc::new(private_key), best_hash),
            user_cert,
        )
        .await
        .map_err(|e| ConnectError {
            kind: ConnectErrorKind::Network,
            message: format!("证书认证出错: {e}"),
            observed_fingerprint: None,
        })?;

    if !auth_res.success() {
        let _ = spawned.child.kill().await;
        return Err(ConnectError {
            kind: ConnectErrorKind::AccessDenied,
            message: format!("当前用户 ({login}) 无权登录此节点，请切换登录用户"),
            observed_fingerprint: None,
        });
    }

    Ok(EstablishedConn {
        handle,
        tsh_child: Some(spawned.child),
        tsh_stderr: Some(spawned.stderr_log),
        host_fingerprint: None,
    })
}

pub async fn connect_direct(
    host: &str,
    port: u16,
    username: &str,
    password: Option<&str>,
    private_key_pem: Option<&str>,
    passphrase: Option<&str>,
    accepted_fingerprint: Option<String>,
) -> std::result::Result<EstablishedConn, ConnectError> {
    let observed = Arc::new(Mutex::new(None));
    let handler = AnySshHandler::Direct(DirectSshHandler {
        accepted_fingerprint,
        observed_fingerprint: Arc::clone(&observed),
    });

    let config = direct_russh_config();
    let addr = format!("{host}:{port}");
    let connect_res = timeout(Duration::from_secs(10), client::connect(config, addr, handler)).await;

    let mut handle = match connect_res {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            let fp = observed.lock().unwrap().clone();
            let err_str = e.to_string();
            let kind = if matches!(e, russh::Error::UnknownKey) {
                ConnectErrorKind::HostKeyRejected
            } else {
                ConnectErrorKind::Network
            };
            return Err(ConnectError {
                kind,
                message: format!("直连 SSH 握手失败: {err_str}"),
                observed_fingerprint: fp,
            });
        }
        Err(_) => {
            return Err(ConnectError {
                kind: ConnectErrorKind::Network,
                message: "直连 SSH 超时（10 秒）".to_string(),
                observed_fingerprint: None,
            });
        }
    };

    let auth_ok = if let Some(pem) = private_key_pem {
        let key = match passphrase {
            Some(pp) if !pp.is_empty() => PrivateKey::from_openssh(pem)
                .and_then(|k| k.decrypt(pp)),
            _ => PrivateKey::from_openssh(pem),
        }
        .map_err(|e| ConnectError {
            kind: ConnectErrorKind::AccessDenied,
            message: format!("私钥解析失败: {e}"),
            observed_fingerprint: None,
        })?;
        let best_hash = handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten();
        handle
            .authenticate_publickey(username, PrivateKeyWithHashAlg::new(Arc::new(key), best_hash))
            .await
            .map(|r| r.success())
            .unwrap_or(false)
    } else if let Some(pwd) = password {
        handle
            .authenticate_password(username, pwd)
            .await
            .map(|r| r.success())
            .unwrap_or(false)
    } else {
        false
    };

    if !auth_ok {
        return Err(ConnectError {
            kind: ConnectErrorKind::AccessDenied,
            message: format!("直连认证失败 ({username}@{host})"),
            observed_fingerprint: None,
        });
    }

    let fp = observed.lock().unwrap().clone();
    Ok(EstablishedConn {
        handle,
        tsh_child: None,
        tsh_stderr: None,
        host_fingerprint: fp,
    })
}

/// Runs a single command on an independent exec channel with a timeout.
pub async fn exec_command(
    handle: &client::Handle<AnySshHandler>,
    cmd: &str,
    timeout_ms: u64,
) -> Result<(String, String, u32, u64)> {
    let start = std::time::Instant::now();
    let res = timeout(Duration::from_millis(timeout_ms), async {
        let mut ch = handle
            .channel_open_session()
            .await
            .context("open exec channel")?;
        ch.exec(true, cmd).await.context("send exec request")?;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_code = 0u32;

        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => exit_code = exit_status,
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok::<_, anyhow::Error>((
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
            exit_code,
        ))
    })
    .await;

    match res {
        Ok(Ok((stdout, stderr, code))) => Ok((stdout, stderr, code, start.elapsed().as_millis() as u64)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(anyhow!("exec command timed out after {timeout_ms}ms")),
    }
}
