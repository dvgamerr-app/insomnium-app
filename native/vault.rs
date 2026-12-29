use uuid::Uuid;
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{Credentials::*, Cryptography::*},
    },
    core::{PCWSTR, PWSTR},
};

pub fn protect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    transform(bytes, true)
}
pub fn unprotect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    transform(bytes, false)
}

fn transform(bytes: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes
            .len()
            .try_into()
            .map_err(|_| "Private data too large")?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if protect {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
        .map_err(|_| "Could not access private data under this Windows login")?;
        let bytes = if output.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(bytes)
    }
}

fn target(id: Uuid) -> Vec<u16> {
    format!("Insomnium/Request/{id}\0").encode_utf16().collect()
}

pub fn store(id: Uuid, auth: &str) -> Result<(), String> {
    if auth.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
        return Err("Auth exceeds the Windows credential limit. Use a private variable.".into());
    }
    let mut key = target(id);
    let entry = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(key.as_mut_ptr()),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        CredentialBlobSize: auth.len() as u32,
        CredentialBlob: auth.as_ptr().cast_mut(),
        ..Default::default()
    };
    unsafe { CredWriteW(&entry, 0) }
        .map_err(|_| "Could not store Auth in Windows Credential Manager".into())
}

pub fn read(id: Uuid) -> Result<String, String> {
    let key = target(id);
    let mut entry = std::ptr::null_mut();
    unsafe {
        CredReadW(PCWSTR(key.as_ptr()), CRED_TYPE_GENERIC, None, &mut entry)
            .map_err(|_| "Missing saved Windows credential")?;
        let data = if (*entry).CredentialBlobSize == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(
                (*entry).CredentialBlob,
                (*entry).CredentialBlobSize as usize,
            )
            .to_vec()
        };
        CredFree(entry.cast());
        String::from_utf8(data).map_err(|_| "Invalid saved Windows credential".into())
    }
}

pub fn remove(id: Uuid) -> Result<(), String> {
    let key = target(id);
    unsafe { CredDeleteW(PCWSTR(key.as_ptr()), CRED_TYPE_GENERIC, None) }
        .map_err(|_| "Could not remove the Windows credential".into())
}
