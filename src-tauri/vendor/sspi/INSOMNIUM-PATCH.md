# Insomnium patch for SSPI

Based on crates.io sspi 0.22.0, revision f73e31c8f988894a7b11eb03ae887e0fbc8f874b. The upstream licenses are retained.

Use stable RSA 0.10 and PKCS#1 0.8 with the vendored Picky version that includes its upstream stable-RSA migration. SSPI protocol sources are unchanged. This patch is for Insomnium's build with SSPI default features disabled.
