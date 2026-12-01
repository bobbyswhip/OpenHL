//! The auth endpoints' TLS identity: `--tls-cert <pem> --tls-key <pem>` (a real certificate),
//! else a self-signed ECDSA P-256 certificate generated once and kept in the store's `meta`
//! table, so its fingerprint — what clients pin — survives restarts. The fingerprint is
//! printed at startup for out-of-band verification.

use std::{path::Path, sync::Arc};

use anyhow::Context;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject};

use crate::store::Store;

pub struct TlsSetup {
    pub config: Arc<rustls::ServerConfig>,
    /// SHA-256 of the leaf certificate (DER).
    pub fingerprint: [u8; 32],
    pub self_signed: bool,
}

pub fn setup(store: &Store, cert_pem: Option<&Path>, key_pem: Option<&Path>) -> anyhow::Result<TlsSetup> {
    let (chain, key, self_signed) = match (cert_pem, key_pem) {
        (Some(c), Some(k)) => {
            let chain = CertificateDer::pem_file_iter(c)
                .with_context(|| format!("reading {}", c.display()))?
                .collect::<Result<Vec<_>, _>>()
                .with_context(|| format!("parsing {}", c.display()))?;
            anyhow::ensure!(!chain.is_empty(), "{}: no certificate", c.display());
            let key = PrivateKeyDer::from_pem_file(k).with_context(|| format!("reading {}", k.display()))?;
            (chain, key, false)
        }
        (None, None) => {
            let stored = store.call_blocking(|r| -> anyhow::Result<Option<(Vec<u8>, Vec<u8>)>> {
                Ok(match (r.meta("tls_cert_der")?, r.meta("tls_key_der")?) {
                    (Some(c), Some(k)) => Some((c, k)),
                    _ => None,
                })
            })??;
            let (cert, key) = match stored {
                Some(ck) => ck,
                None => {
                    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_owned(), "openhl-server".to_owned()]).context("generating the self-signed certificate")?;
                    let (cert, key) = (ck.cert.der().to_vec(), ck.key_pair.serialize_der());
                    // Shared store phase 3: another realm booting at once may store its pair first; every realm
                    // then serves that one.
                    let stored = store.call_blocking(move |r| r.meta_once(&[("tls_cert_der", cert), ("tls_key_der", key)]))??;
                    bevy::log::info!("auth: generated a self-signed TLS certificate (kept in the store)");
                    match <[Vec<u8>; 2]>::try_from(stored) {
                        Ok([c, k]) => (c, k),
                        Err(_) => anyhow::bail!("the store lost the TLS certificate"),
                    }
                }
            };
            (vec![CertificateDer::from(cert)], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)), true)
        }
        _ => anyhow::bail!("--tls-cert and --tls-key go together"),
    };
    let fingerprint = shared::account::cert_fingerprint(chain[0].as_ref());
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("TLS certificate/key")?;
    Ok(TlsSetup { config: Arc::new(config), fingerprint, self_signed })
}
