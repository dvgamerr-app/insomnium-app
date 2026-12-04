# Insomnium patch for oauth2

Based on crates.io oauth2 5.0.0, revision f3424b4b2190c83c6d031fdc71eed2351d49e0df. The upstream licenses are retained.

Apply the source changes from upstream proposal ramosbugs/oauth2-rs#355 at e58e7c2d2b889b45e51f844247c3281e7a2f8f86. Use Jiff for Device Authorization deadlines and Token Introspection timestamps. The browser WebAssembly target enables Jiff's JavaScript clock integration.
