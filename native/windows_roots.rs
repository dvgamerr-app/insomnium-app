#![cfg(windows)]

use std::{
    collections::BTreeMap,
    io,
    sync::atomic::{AtomicBool, Ordering},
};

use rustls::{RootCertStore, pki_types::CertificateDer};
use schannel::{cert_context::ValidUses, cert_store::CertStoreBuilder};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::CRYPT_E_NOT_FOUND;

const SERVER_AUTH: &str = "1.3.6.1.5.5.7.3.1";
const MAX_CERTIFICATES: usize = 16_384;
const MAX_DER_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn load(cancel: &AtomicBool) -> Result<(RootCertStore, [u8; 32]), String> {
    check_cancel(cancel)?;
    let store = CertStoreBuilder::new()
        .read_only()
        .open_current_user("ROOT")
        .map_err(|error| failure("open the Windows ROOT store", error))?;
    check_cancel(cancel)?;
    let mut certificates = store.certs();
    let mut accepted = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut count = 0usize;
    loop {
        check_cancel(cancel)?;
        let certificate = match certificates.next() {
            Some(certificate) => certificate,
            None => {
                // The iterator hides enumeration errors behind None.
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(CRYPT_E_NOT_FOUND.0) {
                    return Err(failure("enumerate the Windows ROOT store", error));
                }
                break;
            }
        };
        count += 1;
        if count > MAX_CERTIFICATES {
            return Err("Windows ROOT store exceeds the certificate limit".into());
        }
        let valid = certificate
            .is_time_valid()
            .map_err(|error| failure("check a Windows root certificate validity", error))?;
        check_cancel(cancel)?;
        if !valid {
            continue;
        }
        let uses = certificate
            .valid_uses()
            .map_err(|error| failure("check a Windows root certificate usage", error))?;
        check_cancel(cancel)?;
        let server_auth = match uses {
            ValidUses::All => true,
            ValidUses::Oids(uses) => uses.iter().any(|oid| oid == SERVER_AUTH),
        };
        if !server_auth {
            continue;
        }
        let der = certificate.to_der();
        total_bytes = total_bytes
            .checked_add(der.len())
            .filter(|total| *total <= MAX_DER_BYTES)
            .ok_or("Windows ROOT certificates exceed 64 MiB")?;
        let fingerprint: [u8; 32] = Sha256::digest(der).into();
        accepted.entry(fingerprint).or_insert_with(|| der.to_vec());
    }
    check_cancel(cancel)?;
    if accepted.is_empty() {
        return Err("Windows ROOT store has no currently valid server authentication roots".into());
    }
    let mut roots = RootCertStore::empty();
    let mut fingerprint = Sha256::new();
    for (digest, der) in accepted {
        check_cancel(cancel)?;
        roots.add(CertificateDer::from(der)).map_err(
            |_| "Windows ROOT store contains an invalid server authentication certificate",
        )?;
        fingerprint.update(digest);
    }
    check_cancel(cancel)?;
    Ok((roots, fingerprint.finalize().into()))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Request cancelled".into())
    } else {
        Ok(())
    }
}

fn failure(action: &str, error: io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("Could not {action} (Windows error {code})"),
        None => format!("Could not {action}"),
    }
}
