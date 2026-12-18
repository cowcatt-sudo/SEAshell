pub mod cert;
pub mod stream;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use russh::client;
use russh::keys::ssh_key::{Algorithm, EcdsaCurve, HashAlg, PublicKey};
use russh::keys::PublicKeyOrCertificate;
use russh::Preferred;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::teleport::cert::verify_host_certificate;

pub const DEFAULT_WINDOWS_TSH_PATH: &str =
    r"C:\Program Files\Teleport Connect\resources\bin\tsh.exe";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TshStatusActive {
    pub username: String,
    pub cluster: String,
    #[serde(default)]
    pub logins: Vec<String>,
    pub valid_until: String,
    #[serde(rename = "profile_url", default)]
    pub profile_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TshNode {
    pub uuid: String,
    pub hostname: String,
    pub addr: String,
    pub public_ip: String,
    pub ssh_port: u16,
    pub all_ips: Vec<String>,
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct RawTshNode {
    metadata: Option<RawTshMetadata>,
    spec: Option<RawTshSpec>,
}

#[derive(Debug, Deserialize)]
struct RawTshMetadata {
    name: Option<String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct RawCmdLabel {
    result: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTshSpec {
    hostname: Option<String>,
    addr: Option<String>,
    #[serde(default)]
    cmd_labels: Option<BTreeMap<String, RawCmdLabel>>,
}

pub fn parse_tsh_nodes_json(raw_json: &[u8]) -> Result<Vec<TshNode>> {
    let raw_nodes: Vec<RawTshNode> =
        serde_json::from_slice(raw_json).context("failed to parse tsh ls json")?;

    let mut nodes = Vec::with_capacity(raw_nodes.len());
    for raw in raw_nodes {
        let meta = raw.metadata.unwrap_or(RawTshMetadata {
            name: None,
            labels: BTreeMap::new(),
        });
        let spec = raw.spec.unwrap_or(RawTshSpec {
            hostname: None,
            addr: None,
            cmd_labels: None,
        });
        let uuid = meta.name.unwrap_or_default();
        let hostname = spec
            .hostname
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| uuid.clone());
        let addr = spec.addr.unwrap_or_default();

        let mut labels = meta.labels;
        let mut public_ip = String::new();
        let mut ssh_port: u16 = 22;
        let mut all_ips: Vec<String> = Vec::new();

        if let Some(cmd_labels) = spec.cmd_labels {
            for (k, v) in cmd_labels {
                let res = v.result.unwrap_or_default().trim().to_string();
                if res.is_empty() {
                    continue;
                }
                if k == "ip_port" {
                    if let Some((host, port_str)) = res.rsplit_once(':') {
                        public_ip = host.trim().to_string();
                        ssh_port = port_str.trim().parse::<u16>().unwrap_or(22);
                    } else {
                        public_ip = res.clone();
                    }
                } else if k == "ips" {
                    for token in res.split(|c: char| c == ',' || c.is_whitespace()) {
                        let t = token.trim();
                        if !t.is_empty() && !all_ips.iter().any(|x| x == t) {
                            all_ips.push(t.to_string());
                        }
                    }
                }
                labels.insert(k, res);
            }
        }

        nodes.push(TshNode {
            uuid,
            hostname,
            addr,
            public_ip,
            ssh_port,
            all_ips,
            labels,
        });
    }
    nodes.sort_by(|a, b| a.hostname.cmp(&b.hostname));
    Ok(nodes)
}

pub async fn list_tsh_nodes(tsh_path: &str) -> Result<Vec<TshNode>> {
    let mut cmd = Command::new(tsh_path);
    cmd.args(["ls", "--format=json"])
        .env("TELEPORT_TLS_ROUTING_CONN_UPGRADE", "true");

    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let output = cmd.output().await.context("failed to execute tsh ls")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("tsh ls failed: {}", stderr.trim()));
    }

    parse_tsh_nodes_json(&output.stdout)
}

pub fn spawn_tsh_login(tsh_path: &str, proxy: &str, connector: &str) -> Result<()> {
    let mut cmd = std::process::Command::new(tsh_path);
    cmd.arg("login");
    if !proxy.trim().is_empty() {
        cmd.arg(format!("--proxy={}", proxy.trim()));
    }
    if !connector.trim().is_empty() {
        cmd.arg(format!("--auth={}", connector.trim()));
    }
    cmd.env("TELEPORT_TLS_ROUTING_CONN_UPGRADE", "true");
    cmd.spawn().context("failed to spawn tsh login")?;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct TshStatusOutput {
    active: Option<TshStatusActive>,
}

const TELEPORT_HOST_KEY_CERTS: &[Algorithm] = &[
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    },
    Algorithm::Ed25519,
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP384,
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha512),
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha256),
    },
];

/// russh client configuration for Teleport connections.
/// Advertises OpenSSH host certificate algorithms (`*-cert-v01@openssh.com`),
/// disables idle disconnect, and uses SSH keepalives instead.
pub fn teleport_russh_config() -> Arc<client::Config> {
    let preferred = Preferred {
        host_key_certificates: Cow::Borrowed(TELEPORT_HOST_KEY_CERTS),
        ..Preferred::DEFAULT
    };
    Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        preferred,
        ..Default::default()
    })
}

/// russh client configuration for direct (non-Teleport) SSH connections.
/// Uses `Preferred::DEFAULT` (does NOT advertise certificate host key algorithms).
pub fn direct_russh_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        preferred: Preferred::DEFAULT,
        ..Default::default()
    })
}

pub fn resolve_tsh_path(configured: Option<&str>) -> String {
    if let Some(p) = configured {
        if !p.is_empty() && std::path::Path::new(p).exists() {
            return p.to_string();
        }
    }
    if let Ok(env_p) = std::env::var("TSH_PATH") {
        if !env_p.is_empty() && std::path::Path::new(&env_p).exists() {
            return env_p;
        }
    }
    if std::path::Path::new(DEFAULT_WINDOWS_TSH_PATH).exists() {
        return DEFAULT_WINDOWS_TSH_PATH.to_string();
    }
    "tsh".to_string()
}

pub fn default_tsh_dir() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow!("cannot determine user home directory"))?;
    Ok(home.join(".tsh"))
}

pub fn extract_proxy_host(profile_url: &str, cluster: &str) -> String {
    let raw = profile_url.trim();
    if raw.is_empty() {
        return cluster.trim().to_string();
    }
    let without_scheme = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let host_port = without_scheme.split('/').next().unwrap_or(without_scheme);
    host_port
        .split(':')
        .next()
        .unwrap_or(cluster)
        .to_string()
}

pub async fn get_tsh_status(tsh_path: &str) -> Result<TshStatusActive> {
    let mut cmd = Command::new(tsh_path);
    cmd.args(["status", "--format=json"])
        .env("TELEPORT_TLS_ROUTING_CONN_UPGRADE", "true");

    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let output = cmd.output().await.context("failed to execute tsh status")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("tsh status failed: {}", stderr.trim()));
    }

    let parsed: TshStatusOutput =
        serde_json::from_slice(&output.stdout).context("failed to parse tsh status json")?;
    let active = parsed
        .active
        .ok_or_else(|| anyhow!("no active Teleport profile; please run tsh login"))?;

    let valid_until: DateTime<Utc> = DateTime::parse_from_rfc3339(&active.valid_until)
        .context("invalid valid_until timestamp")?
        .with_timezone(&Utc);
    if valid_until <= Utc::now() {
        return Err(anyhow!(
            "Teleport certificate expired at {}",
            active.valid_until
        ));
    }

    Ok(active)
}

/// Strict russh `client::Handler` for Teleport connections.
/// Validates the host certificate against cluster CA keys, validity period, and principals.
pub struct TeleportSshHandler {
    pub ca_keys: Vec<PublicKey>,
    pub expected_principals: Vec<String>,
}

impl client::Handler for TeleportSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        match server_public_key {
            PublicKeyOrCertificate::Certificate(cert) => {
                match verify_host_certificate(
                    cert,
                    &self.ca_keys,
                    &self.expected_principals,
                    now_unix,
                ) {
                    Ok(()) => {
                        let principal = cert
                            .valid_principals()
                            .first()
                            .map(String::as_str)
                            .unwrap_or("");
                        tracing::info!(
                            principal = %principal,
                            serial = cert.serial(),
                            "verified Teleport host certificate"
                        );
                        Ok(true)
                    }
                    Err(e) => {
                        tracing::error!("rejecting Teleport host certificate: {e}");
                        Ok(false)
                    }
                }
            }
            PublicKeyOrCertificate::PublicKey { .. } => {
                tracing::error!(
                    "rejecting non-certificate host key on Teleport connection (no insecure fallback)"
                );
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tsh_nodes_with_cmd_labels() {
        let fixture = r#"[
          {
            "metadata": {
              "name": "uuid-node-1",
              "labels": { "env": "staging", "region": "us" }
            },
            "spec": {
              "addr": "",
              "hostname": "node-1",
              "cmd_labels": {
                "ip_port": { "period": "1h0m0s", "result": "192.0.2.10:2222" },
                "ips": { "period": "1h0m0s", "result": "198.51.100.1-254,192.0.2.10,203.0.113.0/24,192.0.2.10" }
              }
            }
          }
        ]"#;

        let nodes = parse_tsh_nodes_json(fixture.as_bytes()).unwrap();
        assert_eq!(nodes.len(), 1);
        let n = &nodes[0];
        assert_eq!(n.hostname, "node-1");
        assert_eq!(n.public_ip, "192.0.2.10");
        assert_eq!(n.ssh_port, 2222);
        assert_eq!(
            n.all_ips,
            vec![
                "198.51.100.1-254".to_string(),
                "192.0.2.10".to_string(),
                "203.0.113.0/24".to_string(),
            ]
        );
        assert_eq!(
            n.labels.get("ip_port").map(String::as_str),
            Some("192.0.2.10:2222")
        );
        assert!(n.labels.contains_key("ips"));
    }
}
