use crate::{
    http,
    identity::{Choices, Selected},
    windows_roots,
};
use rustls::{
    ClientConfig,
    client::WebPkiServerVerifier,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, CertificateRevocationListDer, ServerName, pem::PemObject},
    version::{TLS12, TLS13},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use url::{Host, Url};

#[derive(Clone)]
pub(crate) struct TransportSecurity {
    pub name: ServerName<'static>,
    pub config: Arc<ClientConfig>,
    pub key: [u8; 32],
}

#[derive(Clone)]
struct Material {
    config: Arc<ClientConfig>,
    key: [u8; 32],
}

pub(crate) struct Settings<'a> {
    cancel: &'a AtomicBool,
    identities: Choices<'a>,
    ca: Option<&'a str>,
    crl: Option<&'a str>,
    min: Option<u8>,
    max: Option<u8>,
    verifier: OnceLock<Result<(Arc<WebPkiServerVerifier>, [u8; 32]), String>>,
    materials: Mutex<BTreeMap<Option<Selected<'a>>, Material>>,
}

impl<'a> Settings<'a> {
    pub fn new(cancel: &'a AtomicBool) -> Self {
        Self {
            cancel,
            identities: Choices::default(),
            ca: None,
            crl: None,
            min: None,
            max: None,
            verifier: OnceLock::new(),
            materials: Mutex::default(),
        }
    }
    pub fn set(&mut self, key: &str, value: &'a str) -> Result<bool, String> {
        match key {
            "identity_pem" => {
                return Err("Use identity_pem_for with a specific host and port".into());
            }
            "crl_pem" => {
                if self.crl.replace(value.trim()).is_some() {
                    return Err("Duplicate crl_pem setting".into());
                }
            }
            "ca_pem" => {
                if self.ca.replace(value.trim()).is_some() {
                    return Err("Duplicate ca_pem setting".into());
                }
            }
            "tls_min" | "tls_max" => {
                let version = match value.trim() {
                    "1.2" => 2,
                    "1.3" => 3,
                    _ => return Err("Expected TLS version 1.2 or 1.3".into()),
                };
                let slot = if key == "tls_min" {
                    &mut self.min
                } else {
                    &mut self.max
                };
                if slot.replace(version).is_some() {
                    return Err(format!("Duplicate {key} setting"));
                }
            }
            _ => return self.identities.set(key, value),
        }
        Ok(true)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.min.unwrap_or(2) > self.max.unwrap_or(3) {
            return Err("Minimum TLS version exceeds the maximum TLS version".into());
        }
        Ok(())
    }

    fn trust(
        &self,
        provider: Arc<CryptoProvider>,
    ) -> Result<(Arc<WebPkiServerVerifier>, [u8; 32]), String> {
        let (mut roots, system) = windows_roots::load(self.cancel)?;
        let mut hash = Sha256::new();
        hash.update(system);
        hash.update([self.min.unwrap_or(2), self.max.unwrap_or(3)]);
        if let Some(path) = self.ca.filter(|path| !path.is_empty()) {
            let bytes = http::read_pem(path, "CA certificate bundle", self.cancel)?;
            let before = roots.len();
            for cert in CertificateDer::pem_slice_iter(&bytes) {
                if self.cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled".into());
                }
                let cert = cert.map_err(|_| "Invalid CA certificate PEM")?;
                hash.update(Sha256::digest(cert.as_ref()));
                roots.add(cert).map_err(|_| "Invalid CA certificate")?;
            }
            if roots.len() == before {
                return Err("CA PEM bundle contains no certificates".into());
            }
        }
        let mut builder = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider);
        if let Some(path) = self.crl.filter(|path| !path.is_empty()) {
            let bytes = http::read_pem(path, "certificate revocation list", self.cancel)?;
            let mut lists = Vec::new();
            hash.update(b"crl");
            for item in CertificateRevocationListDer::pem_slice_iter(&bytes) {
                if self.cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled".into());
                }
                let item = item.map_err(|_| "Invalid certificate revocation list PEM bundle")?;
                hash.update(Sha256::digest(item.as_ref()));
                lists.push(item);
                if lists.len() > 32 {
                    return Err("Certificate revocation list bundle exceeds 32 lists".into());
                }
            }
            if lists.is_empty() {
                return Err("Certificate revocation list bundle contains no lists".into());
            }
            builder = builder.with_crls(lists);
        }
        let verifier = builder
            .build()
            .map_err(|_| "Invalid trust or revocation settings")?;
        Ok((verifier, hash.finalize().into()))
    }

    pub fn for_endpoint(&self, url: &Url) -> Result<Option<TransportSecurity>, String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let identity = self.identities.select(url)?;
        if url.scheme() != "https" {
            return Ok(None);
        }
        let name = match url.host().ok_or("Missing endpoint host")? {
            Host::Domain(domain) => {
                ServerName::try_from(domain.to_owned()).map_err(|_| "Invalid TLS server name")?
            }
            Host::Ipv4(ip) => ServerName::IpAddress(ip.into()),
            Host::Ipv6(ip) => ServerName::IpAddress(ip.into()),
        };
        let material = self.material(identity)?;
        Ok(Some(TransportSecurity {
            name,
            config: material.config,
            key: material.key,
        }))
    }

    fn material(&self, identity: Option<Selected<'a>>) -> Result<Material, String> {
        // One file generation per explicit selection across every authority in this call.
        let mut materials = self.materials.lock().map_err(|_| "TLS state unavailable")?;
        if let Some(material) = materials.get(&identity) {
            return Ok(material.clone());
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let (verifier, trust) = self
            .verifier
            .get_or_init(|| self.trust(provider.clone()))
            .as_ref()
            .map_err(Clone::clone)?;
        let versions: &[_] = match (self.min, self.max) {
            (Some(3), _) => &[&TLS13],
            (_, Some(2)) => &[&TLS12],
            _ => &[&TLS13, &TLS12],
        };
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .map_err(|_| "Unsupported TLS versions")?
            .with_webpki_verifier(verifier.clone());
        let mut hash = Sha256::new();
        hash.update(trust);
        let mut config = if let Some(selected) = identity {
            let (chain, key) = selected.load_rustls(self.cancel, &provider)?;
            for cert in &chain {
                hash.update(Sha256::digest(cert.as_ref()));
            }
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|_| "Invalid TLS client identity")?
        } else {
            builder.with_no_client_auth()
        };
        config.alpn_protocols = vec![b"h2".to_vec()];
        let material = Material {
            config: Arc::new(config),
            key: hash.finalize().into(),
        };
        materials.insert(identity, material.clone());
        Ok(material)
    }
}
