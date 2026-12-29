use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Read,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Identity, Url};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

const INPUT_LIMIT: u64 = 1024 * 1024;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Scope {
    host: String,
    port: u16,
}

impl Scope {
    pub(crate) fn parse(authority: &str) -> Result<Self, String> {
        let invalid = || {
            "Client identity scope must be a hostname or bracketed IP with an explicit port"
                .to_string()
        };
        let (host, port) = authority.trim().rsplit_once(':').ok_or_else(invalid)?;
        if !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or_else(invalid)?;
        if host.is_empty()
            || host.contains(['@', '/', '\\', '?', '#', '%'])
            || host
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(invalid());
        }
        let url = Url::parse(&format!("https://{host}:{port}/")).map_err(|_| invalid())?;
        let hostname = url.host_str().ok_or_else(invalid)?;
        Ok(Self {
            host: hostname.to_ascii_lowercase(),
            port,
        })
    }

    pub(crate) fn from_url(url: &Url) -> Option<Self> {
        Some(Self {
            host: url.host_str()?.to_ascii_lowercase(),
            port: url.port_or_known_default().filter(|port| *port != 0)?,
        })
    }

    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.host, self.port)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Slot {
    Pem,
    Pfx,
    Password,
}

pub(crate) fn scoped_setting<'a>(
    key: &str,
    value: &'a str,
) -> Result<Option<(Scope, Slot, &'a str)>, String> {
    let slot = match key {
        "identity_pem_for" => Slot::Pem,
        "identity_pfx_for" => Slot::Pfx,
        "identity_pfx_password_for" => Slot::Password,
        _ => return Ok(None),
    };
    let (authority, entry) = value
        .split_once('=')
        .ok_or("Scoped client identity must use HOST:PORT=value")?;
    let scope = Scope::parse(authority)?;
    let entry = if slot == Slot::Password {
        entry
    } else {
        entry.trim()
    };
    if entry.chars().any(char::is_control) {
        return Err("Invalid scoped client identity setting".into());
    }
    Ok(Some((scope, slot, entry)))
}

#[derive(Default)]
struct Rule<'a> {
    file: Option<(Slot, &'a str)>,
    password: Option<&'a str>,
}

#[derive(Default)]
pub(crate) struct Choices<'a> {
    legacy_pem: Option<&'a str>,
    scoped: BTreeMap<Scope, Rule<'a>>,
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Selected<'a> {
    Pem(&'a str),
    Pfx(&'a str, &'a str),
}

impl<'a> Choices<'a> {
    pub(crate) fn set(&mut self, key: &str, value: &'a str) -> Result<bool, String> {
        if key == "identity_pem" {
            if value.chars().any(char::is_control) {
                return Err("Invalid PEM client identity setting".into());
            }
            if self.legacy_pem.is_some() {
                return Err("Duplicate PEM client identity".into());
            }
            self.legacy_pem = Some(value.trim());
            return Ok(true);
        }
        let Some((scope, slot, value)) = scoped_setting(key, value)? else {
            return Ok(false);
        };
        if self.scoped.len() >= 32 && !self.scoped.contains_key(&scope) {
            return Err("Client identity settings allow up to 32 target origins".into());
        }
        let rule = self.scoped.entry(scope).or_default();
        match slot {
            Slot::Password if rule.password.is_none() => rule.password = Some(value),
            Slot::Pem | Slot::Pfx if rule.file.is_none() => rule.file = Some((slot, value)),
            _ => return Err("Duplicate scoped client identity setting".into()),
        }
        Ok(true)
    }

    pub(crate) fn select(&self, target: &Url) -> Result<Option<Selected<'a>>, String> {
        for rule in self.scoped.values() {
            if rule.password.is_some()
                && !matches!(rule.file, Some((Slot::Pfx, path)) if !path.is_empty())
            {
                return Err(
                    "A scoped PKCS#12 password needs a PKCS#12 identity for the same host and port"
                        .into(),
                );
            }
        }
        let rule = Scope::from_url(target).and_then(|scope| self.scoped.get(&scope));
        let selected = if let Some(rule) = rule {
            match rule.file {
                Some((Slot::Pem, path)) if !path.is_empty() => Some(Selected::Pem(path)),
                Some((Slot::Pfx, path)) if !path.is_empty() => {
                    Some(Selected::Pfx(path, rule.password.unwrap_or_default()))
                }
                _ => None,
            }
        } else {
            self.legacy_pem
                .filter(|path| !path.is_empty())
                .map(Selected::Pem)
        };
        if selected.is_some() && target.scheme() != "https" {
            return Err("Client identity authentication requires an HTTPS target".into());
        }
        if selected.is_some() && (!target.username().is_empty() || target.password().is_some()) {
            return Err(
                "Client identity authentication requires an origin without URL credentials".into(),
            );
        }
        Ok(selected)
    }
}

impl Selected<'_> {
    pub(crate) fn load(self, cancel: &AtomicBool) -> Result<Identity, String> {
        let invalid = match self {
            Self::Pem(_) => "Client identity PEM must contain a certificate and a private key",
            Self::Pfx(_, _) => "Invalid PKCS#12 certificate chain or private key",
        };
        let buffer = self.pem(cancel)?;
        let result = Identity::from_pem(&buffer.0).map_err(|_| invalid.into());
        cancelled(cancel)?;
        result
    }

    pub(crate) fn load_rustls(
        self,
        cancel: &AtomicBool,
    ) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
        let buffer = self.pem(cancel)?;
        let mut certificates = Vec::new();
        for certificate in CertificateDer::pem_slice_iter(&buffer.0) {
            cancelled(cancel)?;
            let certificate = certificate.map_err(|_| "Invalid client identity PEM")?;
            if certificates.len() == 32 {
                return Err("Client identity contains more than 32 certificates".into());
            }
            rustls::server::ParsedCertificate::try_from(&certificate)
                .map_err(|_| "Invalid client identity certificate")?;
            certificates.push(certificate);
        }
        if certificates.is_empty() {
            return Err("Client identity PEM has no certificates".into());
        }
        let mut keys = PrivateKeyDer::pem_slice_iter(&buffer.0);
        let key = keys
            .next()
            .ok_or("Client identity PEM has no supported private key")?
            .map_err(|_| "Invalid client identity private key")?;
        if keys
            .next()
            .transpose()
            .map_err(|_| "Invalid client identity PEM")?
            .is_some()
        {
            return Err("Client identity PEM contains multiple private keys".into());
        }
        cancelled(cancel)?;
        let provider = rustls::crypto::ring::default_provider();
        let identity =
            rustls::sign::CertifiedKey::from_der(certificates.clone(), key.clone_key(), &provider)
                .map_err(|_| "Invalid or mismatched client identity certificate and private key")?;
        identity
            .keys_match()
            .map_err(|_| "Client identity certificate and private key do not match")?;
        cancelled(cancel)?;
        Ok((certificates, key))
    }

    fn pem(self, cancel: &AtomicBool) -> Result<IdentityBytes, String> {
        cancelled(cancel)?;
        let buffer = match self {
            Self::Pem(path) | Self::Pfx(path, _) => read_identity(path, cancel)?,
        };
        cancelled(cancel)?;
        let result = match self {
            Self::Pem(_) => Ok(buffer),
            Self::Pfx(_, password) => platform::from_pfx(&buffer.0, password, cancel),
        };
        cancelled(cancel)?;
        result
    }
}

struct IdentityBytes(Vec<u8>);

impl Drop for IdentityBytes {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

fn read_identity(path: &str, cancel: &AtomicBool) -> Result<IdentityBytes, String> {
    cancelled(cancel)?;
    let path = Path::new(path);
    crate::files::validate_path(path)
        .map_err(|_| "Choose an absolute client identity file path with a valid name")?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let file = options
        .open(path)
        .map_err(|_| "Could not open the client identity file")?;
    let metadata = file
        .metadata()
        .map_err(|_| "Could not inspect the client identity file")?;
    #[cfg(windows)]
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Choose a regular client identity file rather than a linked file".into());
    }
    if !metadata.is_file() || metadata.len() > INPUT_LIMIT {
        return Err("Client identity must be a regular file of up to 1 MiB".into());
    }
    let max = INPUT_LIMIT as usize + 1;
    let mut buffer = IdentityBytes(Vec::with_capacity(max));
    let mut file = file.take(INPUT_LIMIT + 1);
    while buffer.0.len() < max {
        cancelled(cancel)?;
        let start = buffer.0.len();
        let end = (start + 64 * 1024).min(max);
        buffer.0.resize(end, 0);
        let count = file
            .read(&mut buffer.0[start..end])
            .map_err(|_| "Could not read the client identity file")?;
        buffer.0.truncate(start + count);
        if count == 0 {
            break;
        }
    }
    cancelled(cancel)?;
    if buffer.0.is_empty() || buffer.0.len() as u64 > INPUT_LIMIT {
        return Err("Client identity is empty or exceeds 1 MiB".into());
    }
    Ok(buffer)
}

fn cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Request cancelled".into());
    }
    Ok(())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows::{
        Win32::Security::Cryptography::{
            CERT_CONTEXT, CERT_KEY_CONTEXT, CERT_KEY_CONTEXT_PROP_ID, CERT_NCRYPT_KEY_SPEC,
            CERT_STORE_SIGNATURE_FLAG, CRYPT_EXPORTABLE, CRYPT_INTEGER_BLOB, CRYPT_KEY_FLAGS,
            CertCloseStore, CertDuplicateCertificateContext, CertEnumCertificatesInStore,
            CertFreeCertificateContext, CertGetCertificateContextProperty,
            CertGetIssuerCertificateFromStore, HCERTSTORE, NCRYPT_ALLOW_EXPORT_FLAG,
            NCRYPT_ALLOW_PLAINTEXT_EXPORT_FLAG, NCRYPT_EXPORT_POLICY_PROPERTY, NCRYPT_HANDLE,
            NCRYPT_KEY_HANDLE, NCRYPT_PKCS8_PRIVATE_KEY_BLOB, NCRYPT_SILENT_FLAG, NCryptExportKey,
            NCryptSetProperty, PFXImportCertStore, PKCS12_ALWAYS_CNG_KSP, PKCS12_IMPORT_SILENT,
            PKCS12_NO_PERSIST_KEY,
        },
        core::PCWSTR,
    };

    const MAX_CERTIFICATES: usize = 32;

    pub(super) fn from_pfx(
        bytes: &[u8],
        password: &str,
        cancel: &AtomicBool,
    ) -> Result<IdentityBytes, String> {
        cancelled(cancel)?;
        if password.contains('\0') || password.len() > 4096 {
            return Err("Invalid PKCS#12 password format".into());
        }
        let mut password: Vec<u16> = password.encode_utf16().chain([0]).collect();
        let blob = CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_ptr().cast_mut(),
        };
        // A CNG context keeps the imported key in memory, including on unsuccessful attempts.
        let imported = unsafe {
            PFXImportCertStore(
                &blob,
                PCWSTR(password.as_ptr()),
                CRYPT_EXPORTABLE
                    | PKCS12_ALWAYS_CNG_KSP
                    | PKCS12_NO_PERSIST_KEY
                    | CRYPT_KEY_FLAGS(PKCS12_IMPORT_SILENT),
            )
        };
        password.fill(0);
        let store =
            Store(imported.map_err(
                |_| "Could not import the PKCS#12 identity; check the file and password",
            )?);
        let (leaf, key) = find_identity(&store, cancel)?;
        let mut pem = IdentityBytes(certificate_chain(&store, &leaf, cancel)?);
        cancelled(cancel)?;
        let mut pkcs8 = export_key(key)?;
        append_pem(&mut pem.0, "PRIVATE KEY", &pkcs8);
        pkcs8.fill(0);
        cancelled(cancel)?;
        Ok(pem)
    }

    fn find_identity(
        store: &Store,
        cancel: &AtomicBool,
    ) -> Result<(Certificate, NCRYPT_KEY_HANDLE), String> {
        let mut current = Certificate(std::ptr::null_mut());
        let mut result = None;
        let mut count = 0;
        loop {
            let previous = (!current.0.is_null()).then_some(current.0.cast_const());
            // CertEnumCertificatesInStore releases its previous context argument.
            current.0 = unsafe { CertEnumCertificatesInStore(store.0, previous) };
            if current.0.is_null() {
                return result.ok_or_else(|| {
                    "PKCS#12 has no usable client certificate and private key".into()
                });
            }
            count += 1;
            if count > MAX_CERTIFICATES {
                return Err("PKCS#12 contains too many certificates".into());
            }
            cancelled(cancel)?;
            if let Some(key) = acquire(&current) {
                if result.is_some() {
                    return Err("PKCS#12 contains multiple client identities".into());
                }
                let duplicate = unsafe { CertDuplicateCertificateContext(Some(current.0)) };
                if duplicate.is_null() {
                    return Err("Could not retain the PKCS#12 client certificate".into());
                }
                result = Some((Certificate(duplicate), key));
            }
        }
    }

    fn acquire(certificate: &Certificate) -> Option<NCRYPT_KEY_HANDLE> {
        let mut context = CERT_KEY_CONTEXT::default();
        let mut size = std::mem::size_of::<CERT_KEY_CONTEXT>() as u32;
        unsafe {
            CertGetCertificateContextProperty(
                certificate.0,
                CERT_KEY_CONTEXT_PROP_ID,
                Some(std::ptr::from_mut(&mut context).cast()),
                &mut size,
            )
            .ok()?;
            let key = context.Anonymous.hNCryptKey;
            (context.dwKeySpec == CERT_NCRYPT_KEY_SPEC.0 && key.0 != 0).then_some(key)
        }
    }
    fn certificate_chain(
        store: &Store,
        leaf: &Certificate,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        let mut chain = Vec::new();
        append_pem(&mut chain, "CERTIFICATE", leaf.der());
        let mut last = leaf;
        let mut issuers = Vec::new();
        loop {
            cancelled(cancel)?;
            let mut flags = CERT_STORE_SIGNATURE_FLAG;
            let issuer = Certificate(unsafe {
                CertGetIssuerCertificateFromStore(store.0, last.0, None, &mut flags)
            });
            if issuer.0.is_null() || issuer.der() == last.der() {
                break;
            }
            if flags & CERT_STORE_SIGNATURE_FLAG != 0
                || issuer.der() == leaf.der()
                || issuers
                    .iter()
                    .any(|item: &Certificate| item.der() == issuer.der())
                || issuers.len() + 1 >= MAX_CERTIFICATES
            {
                return Err("Invalid or cyclic PKCS#12 certificate chain".into());
            }
            append_pem(&mut chain, "CERTIFICATE", issuer.der());
            issuers.push(issuer);
            last = issuers.last().expect("issuer was appended");
        }
        Ok(chain)
    }

    fn export_key(key: NCRYPT_KEY_HANDLE) -> Result<Vec<u8>, String> {
        let export = |buf, result: &mut u32| unsafe {
            NCryptExportKey(
                key,
                None,
                NCRYPT_PKCS8_PRIVATE_KEY_BLOB,
                None,
                buf,
                result,
                NCRYPT_SILENT_FLAG,
            )
            .map_err(|_| "Could not export the temporary PKCS#12 key for TLS")
        };
        let mut size = 0;
        if export(None, &mut size).is_err() {
            // The imported key is ephemeral, and rustls needs its PKCS#8 bytes in memory.
            unsafe {
                NCryptSetProperty(
                    NCRYPT_HANDLE(key.0),
                    NCRYPT_EXPORT_POLICY_PROPERTY,
                    &(NCRYPT_ALLOW_EXPORT_FLAG | NCRYPT_ALLOW_PLAINTEXT_EXPORT_FLAG).to_ne_bytes(),
                    NCRYPT_SILENT_FLAG,
                )
            }
            .map_err(|_| "Could not prepare the temporary PKCS#12 key for TLS")?;
            export(None, &mut size)?;
        }
        if size == 0 || size as u64 > INPUT_LIMIT {
            return Err("Invalid PKCS#12 private key size".into());
        }
        let mut output = vec![0; size as usize];
        let export_result = export(Some(&mut output), &mut size);
        if export_result.is_err() || size == 0 || size as usize > output.len() {
            output.fill(0);
            return Err("Could not export the temporary PKCS#12 key for TLS".into());
        }
        output.truncate(size as usize);
        Ok(output)
    }

    fn append_pem(output: &mut Vec<u8>, label: &str, der: &[u8]) {
        output.extend_from_slice(format!("-----BEGIN {label}-----\n").as_bytes());
        let mut encoded = STANDARD.encode(der).into_bytes();
        for line in encoded.chunks(64) {
            output.extend_from_slice(line);
            output.push(b'\n');
        }
        encoded.fill(0);
        output.extend_from_slice(format!("-----END {label}-----\n").as_bytes());
    }

    struct Store(HCERTSTORE);
    impl Drop for Store {
        fn drop(&mut self) {
            let _ = unsafe { CertCloseStore(Some(self.0), 0) };
        }
    }

    struct Certificate(*mut CERT_CONTEXT);
    impl Certificate {
        fn der(&self) -> &[u8] {
            let context = unsafe { &*self.0 };
            unsafe {
                std::slice::from_raw_parts(context.pbCertEncoded, context.cbCertEncoded as usize)
            }
        }
    }
    impl Drop for Certificate {
        fn drop(&mut self) {
            if !self.0.is_null() {
                let _ = unsafe { CertFreeCertificateContext(Some(self.0)) };
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub(super) fn from_pfx(_: &[u8], _: &str, _: &AtomicBool) -> Result<IdentityBytes, String> {
        Err("PKCS#12 client identities require Windows".into())
    }
}
