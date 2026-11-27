use std::fs;
use std::path::PathBuf;

use tonic::transport::{Certificate, ClientTlsConfig, Identity, ServerTlsConfig};

use crate::domain::error::{DomainError, DomainResult};

/// Server-side TLS / mTLS PEM file paths for `rusckerd --listen`.
#[derive(Debug, Clone, Default)]
pub struct ServerTlsPaths {
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
    pub client_ca: Option<PathBuf>,
}

/// Client-side TLS / mTLS PEM file paths for `ruscker --endpoint https://...`.
#[derive(Debug, Clone, Default)]
pub struct ClientTlsPaths {
    pub ca: Option<PathBuf>,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
    pub domain: Option<String>,
}

/// Load and validate server TLS/mTLS configuration. Returns `Ok(None)` if no TLS flags were set.
pub fn load_server_tls(paths: &ServerTlsPaths) -> DomainResult<Option<ServerTlsConfig>> {
    match (&paths.cert, &paths.key) {
        (None, None) => {
            if paths.client_ca.is_some() {
                return Err(DomainError::InvalidConfig(
                    "--tls-ca requires both --tls-cert and --tls-key".into(),
                ));
            }
            Ok(None)
        }
        (Some(_), None) | (None, Some(_)) => Err(DomainError::InvalidConfig(
            "both --tls-cert and --tls-key must be specified together".into(),
        )),
        (Some(cert_path), Some(key_path)) => {
            let cert = fs::read(cert_path).map_err(|e| {
                DomainError::InvalidConfig(format!(
                    "read server cert '{}': {e}",
                    cert_path.display()
                ))
            })?;
            let key = fs::read(key_path).map_err(|e| {
                DomainError::InvalidConfig(format!("read server key '{}': {e}", key_path.display()))
            })?;
            let mut cfg = ServerTlsConfig::new().identity(Identity::from_pem(cert, key));
            if let Some(ca_path) = &paths.client_ca {
                let ca = fs::read(ca_path).map_err(|e| {
                    DomainError::InvalidConfig(format!(
                        "read client CA '{}': {e}",
                        ca_path.display()
                    ))
                })?;
                cfg = cfg.client_ca_root(Certificate::from_pem(ca));
            }
            Ok(Some(cfg))
        }
    }
}

/// Load and validate client TLS/mTLS configuration. Returns `Ok(None)` if no TLS flags were set.
pub fn load_client_tls(paths: &ClientTlsPaths) -> DomainResult<Option<ClientTlsConfig>> {
    if paths.ca.is_none() && paths.cert.is_none() && paths.key.is_none() && paths.domain.is_none() {
        return Ok(None);
    }

    let mut cfg = ClientTlsConfig::new();
    if let Some(ref domain) = paths.domain {
        cfg = cfg.domain_name(domain.clone());
    }
    if let Some(ref ca_path) = paths.ca {
        let ca = fs::read(ca_path).map_err(|e| {
            DomainError::InvalidConfig(format!("read CA cert '{}': {e}", ca_path.display()))
        })?;
        cfg = cfg.ca_certificate(Certificate::from_pem(ca));
    }
    match (&paths.cert, &paths.key) {
        (Some(cert_path), Some(key_path)) => {
            let cert = fs::read(cert_path).map_err(|e| {
                DomainError::InvalidConfig(format!(
                    "read client cert '{}': {e}",
                    cert_path.display()
                ))
            })?;
            let key = fs::read(key_path).map_err(|e| {
                DomainError::InvalidConfig(format!("read client key '{}': {e}", key_path.display()))
            })?;
            cfg = cfg.identity(Identity::from_pem(cert, key));
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(DomainError::InvalidConfig(
                "both --tls-cert and --tls-key must be specified together".into(),
            ));
        }
        (None, None) => {}
    }

    Ok(Some(cfg))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{load_client_tls, load_server_tls, ClientTlsPaths, ServerTlsPaths};
    use crate::domain::error::DomainError;

    #[test]
    fn validates_server_and_client_tls_flag_combinations() {
        assert!(load_server_tls(&ServerTlsPaths::default())
            .unwrap()
            .is_none());
        assert!(load_client_tls(&ClientTlsPaths::default())
            .unwrap()
            .is_none());

        // Partial server cert without key rejected
        let partial = ServerTlsPaths {
            cert: Some(PathBuf::from("/tmp/server.crt")),
            key: None,
            client_ca: None,
        };
        assert!(matches!(
            load_server_tls(&partial),
            Err(DomainError::InvalidConfig(_))
        ));

        // CA without server cert/key rejected
        let ca_only = ServerTlsPaths {
            cert: None,
            key: None,
            client_ca: Some(PathBuf::from("/tmp/ca.crt")),
        };
        assert!(matches!(
            load_server_tls(&ca_only),
            Err(DomainError::InvalidConfig(_))
        ));

        // Partial client cert without key rejected
        let client_partial = ClientTlsPaths {
            ca: None,
            cert: Some(PathBuf::from("/tmp/client.crt")),
            key: None,
            domain: None,
        };
        assert!(matches!(
            load_client_tls(&client_partial),
            Err(DomainError::InvalidConfig(_))
        ));
    }
}
