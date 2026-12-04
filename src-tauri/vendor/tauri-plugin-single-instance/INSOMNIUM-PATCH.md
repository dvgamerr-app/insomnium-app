# D-Bus compatibility

Based on crates.io tauri-plugin-single-instance 2.5.0, revision a2364a5f216324439feedeb25b2db74e7b1eba90. The upstream licenses are retained.

Move D-Bus calls to the zbus 6 async API using its default runtime. Preserve the public synchronous interfaces, D-Bus names, and argument dispatch.
