use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use russh::keys::ssh_key::{self, certificate::CertType, Certificate, HashAlg, PrivateKey, PublicKey};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CertError {
    #[error("failed to read file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse OpenSSH private key: {0}")]
    ParsePrivateKey(String),
    #[error("failed to parse OpenSSH certificate: {0}")]
    ParseCertificate(String),
    #[error("no host CA keys found for cluster '{cluster}' in {path}")]
    NoCaKeys { cluster: String, path: PathBuf },
    #[error("host certificate rejected: {0}")]
    HostCertRejected(String),
}

/// Loads Teleport SSH user private key (`~/.tsh/keys/<proxy>/<user>`) and OpenSSH user
/// certificate (`~/.tsh/keys/<proxy>/<user>-ssh/<cluster>-cert.pub`).
pub fn load_user_cert_and_key(
    tsh_dir: &Path,
    proxy_host: &str,
    username: &str,
    cluster: &str,
) -> Result<(PrivateKey, Certificate), CertError> {
    let key_path = tsh_dir.join("keys").join(proxy_host).join(username);
    let key_content = fs::read_to_string(&key_path).map_err(|source| CertError::Io {
        path: key_path.clone(),
        source,
    })?;

    let cert_path = tsh_dir
        .join("keys")
        .join(proxy_host)
        .join(format!("{username}-ssh"))
        .join(format!("{cluster}-cert.pub"));
    let cert_content = fs::read_to_string(&cert_path).map_err(|source| CertError::Io {
        path: cert_path.clone(),
        source,
    })?;

    parse_user_cert_and_key(&key_content, &cert_content)
}

pub fn parse_user_cert_and_key(
    key_openssh: &str,
    cert_openssh: &str,
) -> Result<(PrivateKey, Certificate), CertError> {
    let private_key = PrivateKey::from_openssh(key_openssh)
        .map_err(|e| CertError::ParsePrivateKey(e.to_string()))?;
    let cert = Certificate::from_openssh(cert_openssh.trim())
        .map_err(|e| CertError::ParseCertificate(e.to_string()))?;

    if cert.cert_type() != CertType::User {
        return Err(CertError::ParseCertificate(format!(
            "expected User certificate, got {:?}",
            cert.cert_type()
        )));
    }
    Ok((private_key, cert))
}

/// Loads cluster SSH host CA public keys from `~/.tsh/known_hosts` (`@cert-authority`).
pub fn load_cluster_ca_keys(tsh_dir: &Path, cluster: &str) -> Result<Vec<PublicKey>, CertError> {
    let known_hosts_path = tsh_dir.join("known_hosts");
    let content = fs::read_to_string(&known_hosts_path).map_err(|source| CertError::Io {
        path: known_hosts_path.clone(),
        source,
    })?;

    let ca_keys = parse_cert_authority_lines(&content, cluster);
    if ca_keys.is_empty() {
        return Err(CertError::NoCaKeys {
            cluster: cluster.to_string(),
            path: known_hosts_path,
        });
    }
    Ok(ca_keys)
}

pub fn parse_cert_authority_lines(content: &str, cluster: &str) -> Vec<PublicKey> {
    let mut out = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if !line.starts_with("@cert-authority ") {
            continue;
        }
        // Format: @cert-authority <patterns> <key-type> <base64-key> [comment]
        let mut parts = line.split_whitespace();
        let _marker = parts.next();
        let Some(patterns_str) = parts.next() else {
            continue;
        };
        let Some(key_type) = parts.next() else {
            continue;
        };
        let Some(key_b64) = parts.next() else {
            continue;
        };

        let matched = cluster.is_empty()
            || patterns_str
                .split(',')
                .any(|p| p == cluster || p == format!("*.{cluster}") || p == "*");
        if !matched {
            continue;
        }

        let openssh_pub = format!("{key_type} {key_b64}");
        if let Ok(pk) = PublicKey::from_openssh(&openssh_pub) {
            out.push(pk);
        }
    }
    out
}

/// Builds the list of acceptable host certificate principals for a Teleport target.
/// Always includes `hostname` (including IP or UUID when passed directly),
/// `<hostname>.<cluster>` when `hostname` is not an IP address, and any caller-supplied extras.
pub fn build_expected_principals(
    hostname: &str,
    cluster: &str,
    extra_principals: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |val: String| {
        if !val.is_empty() && !out.contains(&val) {
            out.push(val);
        }
    };

    let host_trimmed = hostname.trim();
    push_unique(host_trimmed.to_string());

    if host_trimmed.parse::<IpAddr>().is_err() && !cluster.trim().is_empty() {
        push_unique(format!("{host_trimmed}.{}", cluster.trim()));
    }

    for extra in extra_principals {
        push_unique(extra.trim().to_string());
    }
    out
}

/// Strictly verifies a Teleport host certificate:
/// 1. Must be `CertType::Host`
/// 2. Must be signed by one of `ca_keys` with valid cryptographic signature & valid_after..=valid_before
/// 3. Must match at least one expected principal (e.g. `hostname`, `hostname.cluster`, IP, or UUID)
pub fn verify_host_certificate(
    cert: &Certificate,
    ca_keys: &[PublicKey],
    expected_principals: &[String],
    now_unix: u64,
) -> Result<(), CertError> {
    if cert.cert_type() != CertType::Host {
        return Err(CertError::HostCertRejected(format!(
            "expected Host cert, got {:?}",
            cert.cert_type()
        )));
    }

    let ca_fps: Vec<ssh_key::Fingerprint> = ca_keys
        .iter()
        .map(|k| k.fingerprint(HashAlg::Sha256))
        .collect();

    cert.validate_at(now_unix, &ca_fps).map_err(|e| {
        CertError::HostCertRejected(format!("CA signature or validity period check failed: {e}"))
    })?;

    if !expected_principals.is_empty() {
        let principals = cert.valid_principals();
        let matched = principals
            .iter()
            .any(|p| expected_principals.iter().any(|exp| exp == p));
        if !matched {
            return Err(CertError::HostCertRejected(format!(
                "principal mismatch: expected one of {expected_principals:?}, cert has {principals:?}"
            )));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rng;
    use russh::keys::ssh_key::{
        certificate::Builder as CertBuilder, private::Ed25519Keypair, LineEnding,
    };

    fn make_ed25519_key() -> PrivateKey {
        let kp = Ed25519Keypair::random(&mut rng());
        PrivateKey::from(kp)
    }

    #[test]
    fn test_parse_user_cert_and_key() {
        let ca_key = make_ed25519_key();
        let user_key = make_ed25519_key();

        let mut builder = CertBuilder::new_with_random_nonce(
            &mut rng(),
            user_key.public_key().key_data().clone(),
            1_000,
            2_000,
        )
        .unwrap();
        builder.cert_type(CertType::User).unwrap();
        builder.key_id("alice").unwrap();
        builder.valid_principal("root").unwrap();
        let user_cert = builder.sign(&ca_key).unwrap();

        let key_pem = user_key.to_openssh(LineEnding::LF).unwrap();
        let cert_str = user_cert.to_openssh().unwrap();

        let (parsed_key, parsed_cert) = parse_user_cert_and_key(&key_pem, &cert_str).unwrap();
        assert_eq!(parsed_cert.cert_type(), CertType::User);
        assert_eq!(
            parsed_key.public_key().fingerprint(HashAlg::Sha256),
            user_key.public_key().fingerprint(HashAlg::Sha256)
        );
    }

    #[test]
    fn test_verify_host_certificate_strict_ca_time_and_principals() {
        let ca_key = make_ed25519_key();
        let other_ca = make_ed25519_key();
        let host_key = make_ed25519_key();

        let mut builder = CertBuilder::new_with_random_nonce(
            &mut rng(),
            host_key.public_key().key_data().clone(),
            1_000,
            2_000,
        )
        .unwrap();
        builder.cert_type(CertType::Host).unwrap();
        builder.key_id("node-1").unwrap();
        builder
            .valid_principal("node-1.teleport.example.com")
            .unwrap();
        builder.valid_principal("192.0.2.8").unwrap();
        let host_cert = builder.sign(&ca_key).unwrap();

        let ca_line = format!(
            "@cert-authority teleport.example.com,*.teleport.example.com {}",
            ca_key.public_key().to_openssh().unwrap()
        );
        let cas = parse_cert_authority_lines(&ca_line, "teleport.example.com");
        assert_eq!(cas.len(), 1);

        let expected = build_expected_principals("node-1", "teleport.example.com", &[]);
        assert!(verify_host_certificate(&host_cert, &cas, &expected, 1_500).is_ok());

        // IP principal
        let ip_expected = build_expected_principals("192.0.2.8", "teleport.example.com", &[]);
        assert_eq!(ip_expected, vec!["192.0.2.8".to_string()]);
        assert!(verify_host_certificate(&host_cert, &cas, &ip_expected, 1_500).is_ok());

        // Expired
        assert!(verify_host_certificate(&host_cert, &cas, &expected, 2_500).is_err());

        // Wrong CA
        assert!(
            verify_host_certificate(&host_cert, &[other_ca.public_key().clone()], &expected, 1_500)
                .is_err()
        );

        // Wrong principal
        assert!(
            verify_host_certificate(&host_cert, &cas, &["other-host".to_string()], 1_500).is_err()
        );
    }
}
