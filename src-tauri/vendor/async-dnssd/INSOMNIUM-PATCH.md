# Insomnium patch for async-dnssd

Based on crates.io async-dnssd 0.5.1, revision 42ce6ab34b7aef31f9201549337120b953ebb9ba. Package checksum is 3d49ffe175ab45bbfd74b548313d9d7cdfff27161a94b007b52eeeb5f9aaa15e. The MIT license is retained.

Replace pin-utils field projection with pin-project-lite for the DNS-SD futures and streams. The callback signatures, polling order and DNS-SD library selection are preserved. See RustSec advisory RUSTSEC-2026-0441.
