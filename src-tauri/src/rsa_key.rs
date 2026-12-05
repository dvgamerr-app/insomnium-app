use openssl::{
    error::ErrorStack,
    pkey::{Id, PKey, PKeyRef, Private},
};

pub(crate) fn from_pem(pem: &str) -> Option<PKey<Private>> {
    // Reject keys that need a password without prompting on the desktop process.
    let key =
        PKey::private_key_from_pem_callback(pem.as_bytes(), |_| Err(ErrorStack::get())).ok()?;
    (key.id() == Id::RSA).then_some(key)
}

pub(crate) fn is_valid(key: &PKeyRef<Private>) -> bool {
    key.rsa().and_then(|rsa| rsa.check_key()).unwrap_or(false)
}
