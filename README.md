# Insomnium

Insomnium is a local-first API client for Windows x64, built with Rust and GPUI. It opens collections from local YAML folders and connects to the endpoints and Git remotes you select. This README describes the current application. See the [feature and compatibility requirements](docs/0-index.md) for the broader target.

## Build and start

Install Rust stable for `x86_64-pc-windows-msvc` through rustup, Visual Studio Build Tools with **Desktop development with C++**, and a Windows SDK that includes the x64 shader compiler `fxc.exe`. In PowerShell, from the repository root:

```powershell
$registryKey = 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots'
$sdkRoot = Get-ItemPropertyValue -Path $registryKey -Name KitsRoot10 -ErrorAction SilentlyContinue
if (-not $sdkRoot) {
    $sdkRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10'
}
$sdkBin = Join-Path $sdkRoot 'bin'
$env:GPUI_FXC_PATH = Join-Path $sdkBin '10.0.19041.0\x64\fxc.exe'
if (-not (Test-Path -LiteralPath $env:GPUI_FXC_PATH -PathType Leaf)) {
    $env:GPUI_FXC_PATH = Get-ChildItem -LiteralPath $sdkBin -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName 'x64\fxc.exe' } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
        Select-Object -First 1
}
if (-not $env:GPUI_FXC_PATH) { throw 'Install a Windows SDK with x64 fxc.exe.' }

cargo +stable fetch --locked --target x86_64-pc-windows-msvc
cargo +stable run --locked --manifest-path tools/Cargo.toml -- dev
if ($LASTEXITCODE -eq 0) { .\target\debug\insomnium.exe }
```

Git actions require Git for Windows on PATH. The portable build includes Grafana k6 **2.4.0** for both Runner modes and standalone assertions. Keep `k6.exe` beside `insomnium.exe`. No separate runtime installation is needed.

### App settings

Press **Ctrl+,** to open Settings. The sidebar switches between Appearance, Network, Data & Storage, Shortcuts and About. A section menu replaces the sidebar on narrow windows. The request tabs stay open. Switch to one to return to Collections. Press **Ctrl+F** in Settings to search across sections by label or technical name, edit a result in place, then press **Esc** to clear the search.

**Appearance** previews themes and editor text. Adjust the request panel split here or drag the divider in a request. Use **Reset** beside a changed option to restore its default. **Data & Storage** shows the active profile path and the local backup when available. **Review backup** shows the effect before you confirm or cancel a restore.

### Accent color

Open **Settings → Appearance → Accent color** to choose one of 11 colors. The accent applies immediately across Light, Dark and Nocturne and is saved in your local profile. Choose Purple to restore the default. HTTP method and status colors keep their meanings.

### Hardware acceleration

Open **Settings → Appearance → Hardware Acceleration**. Turn it on for GPU rendering (default) or off for CPU rendering (WARP). Wait for **Changes saved**, then close and reopen Insomnium. **Active renderer** shows the adapter actually in use. If WARP cannot initialize, the app falls back to automatic adapter selection. This setting affects UI rendering only. WARP can increase CPU usage, and Windows may still use the GPU for desktop composition.

CI installs the current Rust stable toolchain and builds on `windows-latest`. The repository does not pin a Rust release, Visual C++ toolset or Windows SDK installation. The most recent local verification used Rust 1.99.1 for `x86_64-pc-windows-msvc`. `Cargo.lock` fixes dependency versions. Reproducing executable bytes also requires matching the compiler, linker, SDK and build settings. The SDK selection above matches CI's preference for 10.0.19041.0, falling back to the newest installed x64 shader compiler.

## Workflow tests on Windows

After the SDK setup above, copy the packaged `k6.exe` into `target/debug/deps` and run `cargo +stable test --locked -- --test-threads=1` for the default workflows. The full run also needs a graphical Windows session, Git for Windows with Bash and OpenSSL in its standard installation directory, Windows curl.exe, PowerShell 7 and the packaged `k6.exe` in `target/debug/deps`. For local app development, place it in `target/debug` too. Set the shell path in PowerShell 7 and include the opt-in tests.

```powershell
$env:INSOMNIUM_TEST_PWSH = (Get-Command pwsh).Source
cargo +stable test --locked --offline -- --include-ignored --test-threads=1
```

The [feature gap audit](docs/feature-gap-audit.md) maps all 47 requirements to evidence and outstanding checks. The Git HTTPS and OAuth fixtures trust a temporary local CA only in their test clients. Git uses a disposable repository, with host Git settings disabled for the fixture. The clipboard contention test briefly locks the clipboard without replacing its contents. The separate vendor test uses the locked itoa archive and sparse registry index in the local Cargo cache. Run it with `cargo +stable test --locked --offline --manifest-path tools/Cargo.toml -- --include-ignored`. The table links each [plan section](docs/0-index.md) to the behavior exercised. Tests use temporary profiles, a disposable Git repository and local network peers.

| Section | Workflow |
| --- | --- |
| 01 | [Start with empty and populated profiles, close during Send and reopen without replay](tests/windows.rs) |
| 02 | [Save YAML collections and encrypted history, reject stale writes and recover an interrupted profile save](native/workflows/storage.rs) |
| 03 | [Copy, move, delete and reorder folders while preserving ownership](native/workflows/workspace.rs) |
| 04 | [Edit HTTP rows, send exact bytes, recall history and save original response bytes](native/workflows/http.rs) |
| 05 | [Follow redirects, scope cookies, retry, authenticate to a proxy and cancel](native/workflows/transport.rs) · [Check HTTP/2 ALPN, certificate expiry, revocation and scoped client certificates](native/workflows/tls.rs) |
| 06 | [Check authorization precedence, Digest replay, netrc and OAuth cache boundaries](native/workflows/authentication.rs) |
| 07 | [Resolve private variables, history and folder metadata through the workspace depth limit](native/workflows/templates.rs) |
| 08 | [Introspect GraphQL, complete, lint and send a selected operation](native/workflows/graphql.rs) |
| 09 | [Acknowledge WebSocket writes, reconnect SSE and cancel a partial event](native/workflows/streams.rs) |
| 10 | [Run all four gRPC call shapes, compare JSON profiles and cancel a losing hedged attempt](native/workflows/grpc.rs) |
| 11 | [Review Postman, import OpenAPI and WSDL, round-trip SOAP and execute generated cURL in both shells](native/workflows/transfer.rs) |
| 12 | [Run an imported test explicitly, cancel timers and CPU loops, exhaust the memory budget and restart the sandbox](native/workflows/runner.rs) |
| 13 | [Commit selected YAML changes, resolve merge conflicts and check HTTPS refusal with fixture credentials](native/workflows/git.rs) |
| 14 | [Use native menus, cancel dialogs, resize, save, reopen and check UI Automation status and focus](tests/windows.rs) |

These scenarios cover representative workflows. External browser consent, hosted Git services, mixed-DPI hardware, manual release qualification, ZIP checksums and dependency notices remain outside this run.

## Collection files and local profile

Use **＋** in the Collections sidebar to open the standalone **Collections** page. Choose **New collection** or **Open folder**. The request editor, Send controls and response are hidden here. **Close** or **Esc** returns to the previous request tab. To open an existing collection, select its folder in the dialog or drop it into the window. Use **Import** for supported external formats. To open or clone a whole workspace, use the workspace selector in the title bar.

Each collection folder has a `collection.yaml` manifest with its UUID, name and request order. Requests live in individual YAML files. Folders use `folder.yaml` for their name and scoped variables, and named environments live under `environments/`. Collection YAML can contain public variables, request bodies, headers and scripts. Keep credentials in **Headers → Authorization** or **Private environment**. The collection reader bounds scans to 20,000 entries and 64 MiB of YAML, with an 8 MiB limit per YAML file.

Request edits autosave after 500 ms of inactivity. Wait for **Changes saved** or use **Ctrl+S** to save immediately. External edits reload automatically when the editor is clean. Invalid YAML leaves the last valid version open. If a local draft conflicts with disk changes, copy the draft somewhere safe before choosing **＋ → Reload from disk** twice to discard local edits to that collection.

The **Scripts** editor stores test code for each request under `tests`. Opening the collection does not run it. **Import / Spec → Requests → Export YAML** copies public requests across open collections, including scripts, without Auth, private variables or history. Review public values before sharing.

The app remembers the active workspace and uses a local profile keyed to the workspace folder. The default local profile is `%LOCALAPPDATA%\Insomnium GPUI\profile.yaml`. Profiles remember the selected request, preferences and global variables and are limited to 64 MiB. Private environment values, remembered cookies and saved WebSocket message drafts are encrypted using Windows Data Protection API (DPAPI). The app stores request Auth in Windows Credential Manager. Retained history sits beside the profile in `history.sqlite` with DPAPI-encrypted entries. It retains up to 250 entries within a 32 MiB history budget. On reopen it loads up to 25 full entries. Older entries use encrypted summaries and load their saved response on demand, including when a template or script needs it.

The preceding valid profile is kept in `profile.backup.yaml`. It references the collection folders. Use Git to recover earlier versions of the request files themselves. If profile recovery is needed, choose **Restore backup** to review it. **Save** keeps a reviewed backup when the primary profile is valid or missing and no interrupted save is pending. Use **Repair** for an invalid primary or interrupted save when prompted. Recovery checks file identities before replacing the profile and preserves conflicting files for inspection.

## Home and workspaces

On first launch, choose **New request** (Ctrl+N), **Import** (Ctrl+O), **New collection**, **Open workspace** or **Clone from Git**. Paste a cURL command and choose **Review import** to inspect it before importing. Sending is a separate action.

Choose **← Home** in Collections or find **Home** with Ctrl+K. Your request tabs stay open. Filter **Recent** and **Pinned** by request name, method, protocol or workspace. Click a row to open it. Use **⋯** to pin or unpin a request in the active workspace. For another workspace, open it first. Drag the sidebar edge to resize it from 220 to 280 px, or double-click the edge to reset it.

On Home, **Open folder** accepts a workspace or a collection. A collection listed in a parent workspace opens there. A standalone collection opens in **Local workspace**. When workspace names match, Home and the workspace menus show a folder suffix to help you choose.

Home keeps a local index of up to 100 recent requests plus pins per workspace. The index stores display metadata and usage times, without request URLs, headers or bodies. Existing workspaces appear in cross-workspace results after you open them and switch workspaces or quit cleanly.

In **Settings → Appearance → On startup**, choose **Continue where I left off** (default), **Open Home** or **New request**. Passing a workspace or collection directory, `workspace.yaml` or `collection.yaml` to `insomnium.exe` takes priority over this setting. Put `--portable` before the path when using portable mode.

## Collections and editor

The top bar switches workspaces and environments. Choose **Manage workspaces**, **Workspace settings** or **Manage environments** to open a separate tab. Collection settings open in a tab named after the collection. **Settings** (Ctrl+,), **Import / Spec**, **Runner**, **Sync Changes**, **History** and **Console** share the same tab strip. Close any tab with **×** or close the active tab with **Ctrl+W**. The most recently used open tab returns. With no tabs open, the workspace shows **New request**, **New collection** and **Import**. Saved requests remain in **Collections**. Select one to reopen it or press **Ctrl+N** to create a request. A fresh local profile and an empty workspace start without a request. Opening an existing workspace for the first time selects its first request, if available. Saved workspaces restore the tab strip even when it is empty. The overflow menu lists open tabs. Tools last for the current session.

Use **Ctrl+K** to search request names, collections, environments and commands. Move through results with ↑ and ↓, press Enter to select, or Escape to dismiss. Selecting an environment in another collection opens the Environment tab for that collection and leaves the request tabs unchanged. Use the search field in the sidebar to filter the request tree.

Use the Windows File, Request, View and Help menus with Alt. Tab and Shift+Tab move between controls, including multiline inputs, and scroll the focused control into view. Closing a focused request tab with Ctrl+W moves focus to the remaining request’s URL. Enter or Space invokes a focused command. Windows UI Automation exposes field names and button actions. Input values are omitted from the accessibility tree.

Use **New** or **Ctrl+N** to create a request. Type its name and press Enter to move to the URL. Click the arrow beside a collection or folder to expand or collapse it. Double-click a name in the sidebar or a request tab to rename it, or focus a sidebar row and press **F2**. Press Enter or click away to save a valid name, or press Esc to cancel. Use **All** or **Current** to filter collections. Search reveals matches in collapsed groups.

Hover over a group and use **＋** to add a request or folder. A new folder starts with one request in the sidebar. Right-click a row or select **⋯** for its actions. Click a collection or folder name to open its editor. Use the chevron to collapse it. Click the editor title to rename it. Collections have **Variables**, **Authentication**, **Cookies** and **Settings**. Folders have **Variables** and **Settings**. Start in the blank row, use Tab to move between cells and Enter to apply. Click a variable’s status to see which scope supplies its value. **Paste rows** accepts tab-separated cells. **Bulk Edit** accepts one `key=value` per line. Keep secrets in the private environment. The sidebar, variables and Runner treat `A//B` and `A/B` as the same folder. **Duplicate** chooses an unused copy name. Copied groups remap response references to their new request IDs.

Drag the handle on a request to insert it above or below another request, or drop it on a folder or collection. Use **Alt+↑ / ↓** to reorder within the same folder and favorite group. Sidebar ordering is saved separately from Runner execution order. **Move to…** searches existing destinations. Moving across collections asks for confirmation because inherited authentication and variables can change and session credentials are cleared. **Move folder** accepts a full destination in the same collection, such as `Examples/Orders`.

Choose **Delete** in the sidebar or press **Del** on a focused row. **Undo** is available for the most recent request or empty folder deletion for up to 10 seconds in the current workspace. Deleting a nonempty folder or collection requires confirmation. **Request options → Delete** also asks for confirmation. Removing or moving the last request keeps its collection, variables and cookies. Deleting the collection removes its settings and cookies. Renaming a collection carries its live cookie jar and saved-cookie setting to the new name. A copied collection starts with a fresh jar.

Select text in a completed response or history preview with the mouse or keyboard. The preview is read-only and limited to 128 KiB. **Copy** copies the full result for the current view. If that text contains NUL, **Copy Base64** encodes its UTF-8 bytes for the Windows clipboard. For a filtered SSE or WebSocket transcript, **Copy** keeps the full retained capture and **Save view** exports the filtered lines. JSON formatting has an 8 MiB output limit. Use **Save file** for the unformatted response.

Open **History** at the bottom of Collections. Choose a saved response in the sidebar to view it across the full tab. Use **Collections** to return to the request tree. Switch **All requests** to **This request** to see entries across environments with their UTC time when available. **Clear request history** removes only entries for the selected request. **Clear all history** also removes Runner reports. Both actions ask for confirmation. Opening an entry pauses live updates. **Format** uses the recorded protocol. A background request finishing or being cancelled leaves the selected history entry visible. If a private or oversized response cannot enter history, the app holds the most recent such background result in memory. Return to the original request in the same environment to see it. Copy or save it before leaving the tab. Clearing the relevant history or replacing the workspace discards the pending result. Changing the URL, query, method or folder during a send detaches any resulting history entry. You can inspect it in History, but response templates cannot use it. A live preview from the previous route clears when its stream ends. Switching tabs alone keeps the result attached to its original request. Failures without a response store a brief summary and timing without copying the URL, query, credentials, headers, body or raw error into history.

Drag the divider between the editor and response to resize either pane. Tab to **Request panel size** and press Left or Right to adjust the editor from 30% to 70%. On narrow windows the divider runs horizontally, so use Up or Down. Double-click it for equal panes or use Ctrl+Alt+Left and Ctrl+Alt+Right to adjust in five-percent steps. **Save** retains the split. Duplicating a request or copying a group gives the copies independent saved WebSocket messages.

## HTTP requests and responses

Select the elapsed time next to the HTTP status or open **Response → Timeline**. Each line shows one event in chronological order. The duration at the end of a line measures time since the previous event. The final line gives the total time for the exchange. `>` marks outgoing details, `<` marks incoming details and `*` marks client activity. Direct HTTP separates DNS lookup, TCP connection, TLS for HTTPS, sending through response headers, and reading the body. The interval between connection readiness and response headers includes upload, network transit and server processing. A proxy tunnel can add negotiation time to TLS. IP addresses and configured addresses can skip DNS. Redirects and retries have separate events. Events omit URLs, body contents and credential values. **Copy** copies the displayed trace. Failed and cancelled sends keep the events recorded before they stopped. History displays saved timing tables as event lines. Older responses without a trace show only the recorded elapsed time.

Switching protocols keeps a separate body for each protocol on the same request. Inactive bodies are encrypted in the local profile. WebSocket starts with empty initial text on the first switch. Switching back restores the previous body and mode. A protocol change closes the network override editor without applying its draft.

1. Choose **HTTP** and enter a method and URL. In **Params** or **Headers**, type `name=value` or `Name: value` and press Enter to add a row. Use **Bulk edit** to paste a query such as `name=a&name=b` or a list of headers, one per line. Each trailing newline in **Params** represents a trailing `&`. When inserting a tag in a row, close **Manage environments** to resume editing the same row.
2. In **Body**, choose text, JSON, XML, URL-encoded form, multipart, Base64 binary, or no body. XML mode parses up to 250,000 nodes with DTD processing disabled before sending. Use text and an explicit Content-Type for intentionally malformed XML. **Attach** appends a file to a multipart body. Existing name=value lines become ordered JSON rows. Edit the new row’s name, filename and MIME type as needed. Disabled rows are skipped before rendering templates. Multipart serialization preserves ordered part headers, binary values and repeated fields. The generated framing counts toward the 20 MiB limit. Leave Content-Length and Transfer-Encoding unset. A challenge retry reuses the same bytes and boundary. Other body modes switch to binary and replace the body with the selected file. Send with **Send** or **Ctrl+Enter**.
3. Inspect **JSON** or **Body**, **Headers**, **Cookies** and **Timeline**. The body viewer decodes supported text charsets and automatically formats JSON objects and arrays when the input and formatted output each fit within 128 KiB. **Headers** lists name and value pairs. Choose **View text** to see the header lines. **Raw** restores the stored representation, including Base64 for binary data. **Save file** preserves the original payload bytes. Open the filter menu for **Format**, which pretty-prints JSON/XML or accepts a JSON Pointer, JSONPath, XPath, or text search according to the body type. **Media** displays supported images (first frame for GIF) and previews CSV/TSV, multipart, inert HTML text with list, table and preformatted layout, and audio metadata. For HTML, **Copy** and **Save view** include the full inert text even when the window shows only the first 128 KiB. Media text input is limited to 1 MiB and HTML output to 8 MiB. For a PDF response, **Media** uses the Windows PDF renderer on the captured bytes. Use **PDF back** and **PDF next** to move between pages.
4. **Copy** copies the selected output. **Browse** selects a destination for **Save file**. **Save file** saves the original body or decoded binary bytes. **Save view** writes the formatted result when available. Existing destination files are refused.

**Rows** in Headers, HTTP/GraphQL Query and URL-encoded HTTP forms shows up to 2,048 ordered entries. In **Body**, select **form** before choosing **Rows**. Enter each form row as an encoded name and value, for example `tag=a%26b`. A successful binary attachment replaces the form, including its disabled rows. Select an entry, edit its text and choose **Replace row**. **Add row** appends a new entry. **Earlier**, **Later**, **Enable** or **Disable**, and **Remove row** act on the selected entry. **Extract query** moves parameters out of the URL in front of the Query entries and preserves the fragment. Use this to reorder manual parameters alongside OpenAPI-generated ones. **Bulk edit** shows enabled entries. Disabled rows remain in the profile and native JSON export. They are excluded from rendering and cURL commands. For interleaved names such as X-A, X-B, X-A, Send automatically selects exact order on a compatible direct route with `proxy=off` and `redirects=off`. HTTPS also needs `http=1.1`. Other routes reject interleaved headers before sending. Group repeated names together to keep your existing route if their relative positions do not matter.

For direct HTTP/1.1, enter these **Network** settings to preserve the spelling and order of your header rows on the wire.

```text
header_order=exact
proxy=off
redirects=off
```

This direct mode uses Hyper and rustls. Your rows come first, including repeated names, empty values, Content-Type and manual Authorization or Cookie. The client adds generated headers afterward. Leave **Signing** empty and omit message framing headers. A single Host row must match the URL authority. Direct mode accepts `resolve` and `ip` settings. HTTP/2 and proxy authentication are unavailable in this mode. HTTPS uses Windows trust and accepts TLS bounds, `ca_pem`, `crl_pem` and scoped client identities. Response compression supports gzip and deflate.

A cURL export expresses the direct route with `--http1.1 --noproxy '*' --no-location`. Importing all three explicit options together with compatible settings selects exact ordering. For cURL, use `-H 'X-Empty;'` to send an empty field. `-H 'X-Empty:'` suppresses the custom field. Import refuses unsupported suppression of built-in headers.

**Play audio** plays the captured response in Windows. Use **Stop audio** to stop it. Supported signatures include WAV, MP3, FLAC, ADTS AAC, and Ogg Opus or Vorbis. Playback depends on Windows codec availability. Both PDF preview and audio playback use in-memory response bytes, with a 20 MiB input limit.

Multipart JSON parts accept an optional `encoder` of `base64`, `quoted-printable`, `binary`, `7bit` or `8bit`. The separate `base64: true` input flag decodes the source before transfer encoding.

## Network, TLS and cookies

Open **Settings → Network** for HTTP, Proxy and TLS & Certificates. The timeout fields use seconds with up to three decimal places. **Advanced defaults** uses milliseconds for `timeout_ms` and `connect_timeout_ms`. Choose **Apply session defaults** to validate and apply all pending Network edits together. Invalid settings leave the active defaults unchanged. Apply or discard pending edits before connecting Local to a Git workspace. In Proxy, removing the last bypass entry sets an explicit empty list. Reset removes the override and restores system bypass rules. Switching sections or request tabs keeps drafts. Closing Settings with pending changes offers Apply, Discard or Cancel. Network defaults and request overrides last for this session.

For HTTP, GraphQL, WebSocket and SSE, **Params → Bulk edit** accepts one `key=value` per line or an `&`-separated query. **Request options → Request network** shows the effective timeout, HTTP version and redirect limit. **Inherited** uses the session default. Edit a value to make it **Custom**, or choose **Inherit** to remove that override. **Edit session defaults** opens Network. Enter one `key=value` setting per line in **Advanced overrides**. A request-level `resolve` entry replaces only the default entry for the same hostname. When exact header ordering conflicts with the merged settings, **Use HTTP/1.1 · Proxy off · Redirects off** is available if those request overrides resolve the conflict.

```text
timeout_ms=30000
redirects=5
http=auto
compression=on
proxy=off
ip=prefer_ipv4
resolve=api.example.test=192.0.2.10,2001:db8::10
tls_min=1.2
```

- `timeout_ms` accepts 1–300,000 milliseconds and defaults to 30,000. It covers the entire exchange including retry delays. `connect_timeout_ms` sets a shorter connection deadline within this budget (default 10,000 ms). On the standard HTTP route, `max_response_bytes` limits both received and decoded data to 1–20,971,520 bytes. Network details list response trailers separately from the headers. `http=auto` leaves protocol selection to the client. Use `http=1.1` for HTTP/1.1 or `http=2` for HTTP/2 prior knowledge. `compression=off` disables automatic gzip, Brotli, and deflate decompression. HEAD and responses with status 204, 205 or 304 retain their representation headers without decoding a body. The default HTTP transport limits both compressed and decoded bodies to 20 MiB.
- `ip=auto` uses the default address order. `ip=prefer_ipv4` and `ip=prefer_ipv6` order addresses by preference. `ip=ipv4` and `ip=ipv6` require that family. Use one `resolve=hostname=IP[,IP]` line per host, up to 32 hosts, to override local DNS resolution while preserving the URL hostname for HTTP and TLS. A proxy that resolves the target remotely uses its own DNS.
- Use `connect_to=HOST:PORT=TARGET:PORT` to change the connection destination for an exact origin while retaining the URL authority, TLS hostname and signing target. Bracket IPv6 addresses. Matching routes bypass the system proxy and conflict with an explicit proxy. An empty destination clears an inherited route. Use `crl_pem=PATH` for local PEM certificate revocation lists. CA and revocation files accept absolute or relative local paths up to 1 MiB per file. UNC paths, mapped remote drives and links in the path are refused. Client identities require absolute paths to regular files up to 1 MiB. The app does not fetch revocation lists online.
- Use `proxy_bypass_for=api.example.com:443=on` for a direct connection to this exact host and port for HTTP, GraphQL, WebSocket or SSE. A request-level `off` clears an inherited rule for that scope. Other proxy exclusion rules continue to apply.
- `proxy=system` uses the client's default proxy configuration, and `proxy=off` disables it. Explicit proxy URLs support `http://`, `https://`, `socks4://` and `socks5://` with local DNS, and `socks4a://` and `socks5h://` with proxy DNS. SOCKS4 and SOCKS4a require a URL without credentials. For Basic or SOCKS5 authentication, supply credentials in the proxy URL. `no_proxy` or `proxy_bypass` accepts up to 128 comma-separated domains, IPs, or CIDR ranges, or `*` for all destinations. DNS exclusions match names with or without a final root dot. A bypass list with `proxy=system` uses the proxy environment variables.
- For proxy Digest, put `proxy=http://host:port` or `proxy=https://host:port`, `proxy_auth=digest`, `proxy_username=USER` and `proxy_password=PASSWORD` on separate lines in the same Network editor. Use a proxy URL without credentials. An explicit request proxy replaces the default proxy and its credentials. Check bypass rules including `NO_PROXY` before sending. Use `no_proxy=` to clear the inherited list for this route.
- For HTTP destinations, proxy Digest works with **Send** and confirmed **Run** suites over HTTP/1.1. The proxy receives the request body before the challenge and again on authentication. Digest can retry a complete challenge on a new connection to the same proxy even if the proxy closes the first connection. Use a replayable body, clear **Signing**, and use **Headers → Authorization** for an origin Authorization header. Redirects are disabled. `connect_to`, scripts and schema discovery are unsupported on this route. The result stays out of saved history.
- For HTTPS destinations, **Send** and confirmed **Run** suites support WinHTTP CONNECT through an explicit named HTTP proxy such as `proxy=http://proxy.example:8080`. Choose `proxy_auth=digest`, `proxy_auth=ntlm` or `proxy_auth=negotiate` and supply a nonempty username and password on the same Network layer. Windows uses the selected scheme only after a matching proxy challenge. WinHTTP can silently bypass a named proxy for a loopback destination. Insomnium rejects those CONNECT requests before sending anything. Use a non-loopback destination or explicitly turn the proxy off for a direct request. Digest also accepts explicit IP addresses for the proxy. This route requires Windows certificate trust. Set `winhttp_revocation=on` to request Windows certificate revocation checks on WinHTTP routes. It accepts HTTP/1.1, TLS version bounds, timeout and compression settings. Supply origin credentials separately in **Headers → Authorization**. Conflicting bypass rules, redirects, custom trust, client identities, **Signing**, schema discovery and scripts are unsupported.
- `redirects=on` allows up to 10 same-origin hops. Use `redirects=off` or a limit from 0 to 50 to change that behavior. Any nonempty **Signing** configuration stops redirects, including when a manual Authorization header takes precedence. Cross-origin redirects and redirect URLs with embedded credentials also stop at the redirect response. The network details show redirect status codes and decisions.
- `tls_min` and `tls_max` accept `1.2` or `1.3`. `ca_pem` and `identity_pem` take file paths for a CA bundle and a PEM certificate/private-key pair. Use `identity_pem_for=HOST:PORT=PATH` or `identity_pfx_for=HOST:PORT=PATH` to scope an identity to an HTTPS host and port. For a password-protected PKCS#12 file, add `identity_pfx_password_for=HOST:PORT=PASSWORD` for the same target. When a scoped client identity is selected, a matching `no_proxy` rule connects directly. The app refuses to send a client identity through an HTTPS proxy. These settings remain in memory for the current session.

Open the collection tab and select **Cookies**. **Clear cookies** affects only the named collection. Search the domain groups, click a cookie name to edit or remove that specific cookie, or choose **Add cookie**. HTTP, GraphQL, WebSocket, and SSE use this jar, and an explicit `Cookie` header takes precedence. WebSocket uses HTTP cookie rules for `ws://` and HTTPS cookie rules for `wss://`. Runner sends use an isolated jar per request.

Cookies stay in memory by default. To keep unexpired persistent cookies for this collection between launches, confirm **Remember cookies** in the collection’s **Settings**. DPAPI protects those cookies in the local profile. For example, `session=value; Path=/` expires when the app closes, while `preference=value; Path=/; Max-Age=3600` can be remembered. Choose **Use session only** to remove the stored copy from the current workspace file. Older backups may retain it. Live responses show the original headers. New history entries omit `Set-Cookie`, `Set-Cookie2`, and their continuation lines, regardless of the cookie persistence setting.

## Authentication

Session tokens and selected netrc credentials are scoped to the request, collection, active environment and URL origin. Removing an environment also retires its session tokens and detaches its historical responses from template lookup. Deleting a request or group, or moving a request to another collection, detaches its previous history even if a later request reuses its ID. Moving between collections clears per-request network and signing settings. Previously saved history remains available for manual review.

In **Headers → Authorization**, choose **Authorization header**, enter the value, then choose **Apply override**. **Cancel override** keeps the previous credential. Choose **Inherit from collection** or **No Auth** to clear that override. Manual Authorization takes priority over **Signing**. Signing settings are session-only. Choose a scheme and enter its settings as separate `key=value` lines. Command export refuses nonempty Signing settings rather than silently omitting authentication. Clear Signing and review explicit Auth credentials before copying a command.

| `scheme` | Fields |
| --- | --- |
| `basic` | `username`, `password` |
| `bearer` | `token` |
| `digest` | `username`, `password` |
| `ntlm` or `negotiate` | `authority=host.example.com:443`, `username`, `password` |
| `api_key` | `in=header` or `in=query`, `name`, `value` |
| `aws` | `access_key`, `secret_key`, `region`, `service`, optional `session_token` |
| `oauth1` | `consumer_key`, `consumer_secret`, optional `token` and `token_secret`, optional `prefix` (OAuth by default, `NO_PREFIX` omits the scheme), `signature_method` accepts `HMAC-SHA1` or `HMAC-SHA256` |
| `hawk` | `id`, `key`, optional `algorithm=sha256` or `sha1`, `ext`, `validate_payload` |
| `asap` | `issuer`, `audience`, `private_key`, `key_id` (or embedded in the key URI), and optional `subject`, `additional_claims`, `claims_mode`, `algorithm`, `expiry_seconds` |

- Windows authentication uses a fresh direct WinHTTP session on explicit **Send** or confirmed **Run**. It requires a named HTTPS host and an exact host and port. Credentials are supplied only after a matching server challenge. Ambient sign-in, redirects, proxies, custom trust settings, and schema discovery are unavailable in this mode.
- Digest handles HTTP server challenges with replayable bodies. It supports MD5, SHA-256, and SHA-512-256, including their session variants. It can retry a stale nonce once and verifies `Authentication-Info` response proof when present for `qop=auth` or `qop=auth-int`. Digest requests default to identity encoding. Explicitly compressed responses retain the encoded bytes for proof verification. The client checks server proofs in response headers and trailers.
- ASAP issues a fresh Bearer JWT locally. Enter `audience` as text or a JSON array of strings. Use an unencrypted `private_key` as PEM with literal `\n` separators, Base64 DER or PEM, or a `data:application/pkcs8;kid=…;base64,…` URI. The default `claims_mode=legacy` uses RS256 and a 600-second expiry. `claims_mode=postman` adds RS384/RS512, PS256/384/512, and ES256/384/512 with a configurable expiry of 1–3,600 seconds. Use `additional_claims` for a single-line JSON object. The app does not discover keys or cache generated ASAP tokens.
- In **Headers → Authorization**, choose **.netrc** and open a UTF-8 `.netrc`, `_netrc`, or `netrc` file of up to 64 KiB. The app uses `machine <host> login <user> password <password>` or a matching `default` fallback. The resulting Basic credentials are bound to the request's HTTPS or WSS origin and stay in memory. Select the file again after restart or a change of origin. netrc macros are unsupported.
- AWS uses SigV4 request headers. AWS presigned URLs, OAuth1 RSA signatures and signed streaming bodies remain outside the built-in signer.

Click a collection and open **Authentication**. Check the API origin and the request list, then enter a Bearer token or Authorization value and choose **Save changes**. You can insert a variable reference in the token field. For OAuth 2.0 select the grant and **Get token for collection**. The collection shares one credential, OAuth expiry, refresh token and request opt-outs across all environments. Only HTTP and GraphQL requests matching the saved scheme, host and port inherit it. **Remove authentication** clears the default for the whole collection. Windows encrypts the credentials in the local profile and backup. They stay out of collection YAML and Git. If an older profile has multiple credentials, choose one in **Collection → Authentication** and confirm the replacement. Until then they stay encrypted and inactive. Request Authorization headers, request Auth and Signing take priority. In a request, open **Headers → Authorization** and choose **Inherit from collection**, **No Auth**, **Authorization header**, **OAuth 2.0** or **.netrc**. Collection OAuth refresh uses the collection's own provider and token.

In **Headers → Authorization**, choose an OAuth 2.0 grant and click **Token**. Set **Token prefix** before acquiring a token. Leave it empty for Bearer, use `NO_PREFIX` to send only the access token, or enter an HTTP authentication scheme. Manual Authorization headers take precedence. Every grant needs a client ID. Except for the two Implicit modes, provide an HTTPS token endpoint. For any grant with a token endpoint, choose client authentication with `basic` (default) or `body` (form fields). If credentials were entered before a valid endpoint or the provider origin changed, review the destination and click **Token** again to confirm. The app exchanges tokens without following redirects.

| Grant | Settings |
| --- | --- |
| Client credentials | Client secret and optional scope, audience, resource URI and HTTP or HTTPS Origin. |
| Authorization code | Manually acquired code, the original redirect URI, and the original PKCE verifier when used. |
| Refresh token | An existing refresh token and optional scope. |
| Browser login | HTTPS authorization URL and a client registered for `http://127.0.0.1:<dynamic-port>/oauth/callback`. Opens the Windows default browser and uses state validation and PKCE S256. |
| Implicit | Requires an HTTPS authorization endpoint that supports `response_mode=form_post` and the same loopback registration as Browser login. The app accepts a state-bound Bearer access token by POST. |
| Implicit (fragment) | For HTTPS providers that return the token in a URL fragment by default. Use the same loopback registration and enable JavaScript in the browser. The callback page clears the fragment from the address bar and posts it to the same local origin for state and Bearer validation. |
| Token exchange | Subject token, optional token-type URI, audience, and scope. The default token type is `urn:ietf:params:oauth:token-type:access_token`. |
| Password | Username, password, and optional scope for a provider that still permits this grant. |

An acquired Bearer token is bound to the request's rendered `https://` or `wss://` origin, including its scheme, host, and port. The app checks the token lifetime while preparing each request. For request-only OAuth, use **Token** again after a change of origin or an app restart. When the provider issues a refresh token, select **Refresh token**, supply the same token URL and client ID and leave the refresh field blank to reuse it in this session. Use **Token** for a manual refresh. To refresh automatically on expiry, keep the original token prefix, select **Refresh token**, leave the refresh field blank and enable **Refresh on Send**. This setting applies to **Send**, confirmed **Send raw query**, **Schema** and **Schema + metadata** on the open request. Changing provider settings requires re-enabling it. Changing the pending request or OAuth settings during refresh prevents the pending send. If the provider has already rotated the cached refresh token when you cancel or change settings, the session keeps the replacement only for the matching owner and original credentials. Cancel leaves the access token unchanged and stops the pending send. A rejected cached refresh token is cleared. Choose **Forget token** to remove session credentials. Access and refresh tokens stay in memory. Saved Auth settings use Windows Credential Manager. Store credential header values as private variables.

## Environments and templates

Use `{{ ["a|b"].name | upper }}` for an environment key containing a pipe. Completion quotes special keys automatically. In a `set` or `for` source, `["a|b"]` is still a one-item JSON array. Use `['a|b']` for the variable itself. If a saved environment no longer exists, the collection reopens with its base selection.

Use `{{ ITEMS | join(', ', 'name') }}` for a JSON array of objects or `{{ TEXT | replace('old', 'new', 2) | title }}` for bounded replacements. Other filters include `first`, `last`, `reverse`, `indent(2, true)`, `truncate(60)` and `nl2br`. Inline and block conditions accept environment paths, quoted text, numeric literals, `==`, `!=`, numeric `<`, `<=`, `>`, `>=`, `not`, `and` and `or`. Nested JSON fields keep their types in conditions. A JSON number and its quoted text differ. Numeric literals take precedence over numeric variable names in conditions. For example, `{{ USER | upper if USER else 'guest' }}` evaluates only the selected branch.

Use conditional blocks for longer sections, for example `{% if USER %}Hello {{ USER }}{% elif TEAM %}Hello {{ TEAM }}{% else %}Welcome{% endif %}`. Blocks accept the same conditions, nest up to 16 levels and skip lookups in inactive branches.

Use `{% set rows = ITEMS %}{% for row in rows %}{{ row.name }}{% if not loop.last %}, {% endif %}{% else %}Empty{% endfor %}` with a JSON array. Assignments can use quoted text, JSON literals, variables, saved responses and filters. Local variables preserve JSON numbers, booleans and null. Use `rows[loop.index0]` for a dynamic index. When a literal key and a property have the same spelling, choose `["obj.x"]` for the literal key or `["obj"].x` for the property. Each field and recursively expanded environment value has its own local scope. Loop assignments expire after each iteration. Use `loop.index`, `loop.index0`, `loop.revindex`, `loop.revindex0`, `loop.length`, `loop.first` and `loop.last`. A render shares 4096 expansion steps including loop iterations. Local sources are limited to 1 MiB each and 4 MiB in total.

Read saved history with `{{ response.body('ID', '/data/name') }}`, `{{ response.header('ID', 'X-Page') }}`, `{{ response.raw('ID') }}`, `{{ response.status('ID') }}` or `{{ response.url('ID') }}`. The last form needs a literal stored URL. An optional final environment name selects the source environment. Otherwise the source collection’s active environment applies. These selectors require a recorded send in that environment. They never resend requests. Imported response references with unknown or ambiguous owners are inactive.

In **Manage environments**, add or edit a variable by key and choose its visibility. In **Bulk Edit** and the collection’s **Variables** tab, use one `KEY=value` assignment per line. Lookup proceeds from global values through collection and enclosing folder scopes, then the selected named environment, then **Private environment** overrides. Use **Use env** to select or create a named environment. Private variables are encrypted in the local profile. OAuth credentials acquired on individual requests stay in memory. Collection OAuth credentials persist locally and expired access tokens must be refreshed. Requests that use private values, session tokens, or signing settings are excluded from ordinary persisted history.

Use **URL tags** beside the URL or **Insert tag** in **Body**, **Headers**, **Params**, or **Headers → Authorization** to insert a variable or built-in template at the cursor. **Message tags** targets the WebSocket and live gRPC message editor. Search by name, source or expression. Click a result or press **Enter** to choose the first result on the current page. Use **Previous** and **Next** to browse 50 choices at a time. Search covers all eligible retained source and environment pairs. A cancelled or incomplete latest response hides the source until a usable result arrives. Edit the expression or type your own, then press **Enter** or click **Insert tag**. Ordinary expressions are wrapped in `{{ }}`. Complete legacy tags in `{% %}` are preserved. Focus returns to the editor. If the selected source disappears, reopen the picker. **Cancel** leaves the editor unchanged.

- Use `{{ KEY }}` for substitutions. JSON-valued variables support property and array access, such as `{{ account.items[0].id }}`. Filters chain from left to right, for example `{{ KEY | trim | lower | urlencode }}`. Use `{{ missing | default('guest') }}` for absent variables or properties and `default('guest', true)` to include empty strings. Quoted keys such as `{{ account['display name'] }}` work with JSON objects. Filters include `upper`, `lower`, `trim`, `urlencode`, `capitalize`, `length`, `escape`, `string`, and `safe`. The renderer also accepts legacy hash, Base64, UUID and timestamp tags delimited by `{%` and `%}`. Legacy `{% jsonpath OBJ, '$.items[0].id' %}` uses the first match. Legacy `{% file 'label' %}` and `{% prompt 'label' %}` read only an explicitly bound session input by name. A path in an import grants no file access. Unquoted legacy arguments can resolve environment names with the `_.` prefix, such as `{% base64 'encode', 'normal', _.USER %}`.
- `{{ uuid }}` creates a UUID, `{{ timestamp }}` returns Unix seconds, and `{{ date.iso }}` returns the current UTC time in RFC 3339 format. `{{ hash.sha256 "text" }}` returns the hexadecimal SHA-256 digest of UTF-8 text. Base64 and URL encoding and decoding accept JSON string arguments, for example `{{ base64.encode "text" }}` or `{{ url.decode "a%20b" }}`.
- Use `$.items[*].id` or `$..id` in **Format** or `{{ response.body('ID', '$.items[*].id') }}`. JSONPath accepts named or quoted properties, array indexes (including negative indexes), wildcards and recursive descent. A single string returns raw text. Multiple matches produce a JSON array. No match is an error. Arrays retain their order. Object keys follow the JSON parser’s sorted order. The selector is limited to 8192 bytes and 128 steps, with a traversal budget of 100,000 visits and 1 MiB of output. Script expressions, predicates, unions and slices are unsupported.
- `{{ json.pointer "/id" {"id":42} }}` selects a value from a JSON literal. `{{ response REQUEST_ID /data/id }}` reads an existing response by request ID and JSON Pointer. Omit the pointer for the retained response body. Response templates read history without sending another request.

In **Request options → Request network → Session inputs**, enter an input name and a masked value for **Bind prompt**, or select **Text file** or **Base64 file** to grant access to one selected file. **Read OS**, **OS info** and **Bind cookie** require confirmation of the name. Select **Cancel** to withdraw the pending confirmation. Use **Insert tag** to reference these snapshots with `{{ prompt "label" }}`, `{{ file "label" }}`, `{{ file.base64 "label" }}`, `{{ os "NAME" }}` or `{{ cookie "name" }}`. They stay in memory for this request and URL. Opening another request or selecting **Clear inputs** removes them. A manually confirmed suite can use matching request and destination bindings. Script workers never receive them.

For a Windows snapshot, enter `arch`, `platform`, `freemem`, `release`, `hostname`, `userInfo` or `cpus` as the input name and confirm **OS info**. The legacy tag `{% os 'cpus', '$[0].model' %}` selects one property. `{{ os.info "cpus" }}` reads the full bound snapshot. **Read OS** still binds an environment variable. A prompt can use a Unicode title or its explicit storage key. Imported prompt defaults never provide a value automatically. A legacy cookie tag requires a bound cookie and the same destination URL.

Legacy request tags refer to the request being rendered. Examples include `{% request 'name' %}`, `{% request 'folder', '', 1 %}`, `{% request 'parameter', 'q' %}`, `{% request 'header', 'Accept' %}` and `{% request 'url' %}`. Cookie references require a binding. Credential headers and OAuth tokens are unavailable through request metadata.

## GraphQL

Select **GraphQL** and enter a query or an envelope with `query`, `variables`, and `operationName`. **Send** checks the rendered document, operation selection and variables locally. Subscriptions require one merged root field and exclude introspection at the root. Directives on variable definitions must use constant arguments. For other unsupported syntax, confirm **Send raw query** to bypass document validation for one send. Envelope checks still apply. **Operations** lets you select a named operation, and **Apply query** applies the supplied operation and variables to the body. **Schema** fetches introspection from the endpoint. **Schema + metadata** also requests `isOneOf`, directive repeatability and deprecated arguments. **Lint query** checks custom directive placement, arguments and repetition using the loaded schema. Use SDL or the metadata option for repeatable directives. For an older server that rejects this field, use **Schema**. The client does not automatically resend the query. **Load schema** accepts pasted SDL or introspection JSON. The session caches up to four parsed schemas bound to request and connection settings. **Forget schema** clears the active request’s entry. Enter a type prefix such as `Look` and choose **Complete** to find types such as `LookupResult`. An exact type or operation root lists its members. Use a dotted prefix such as `query.lo` to narrow those choices. Select a result to update the selector. Editing the query clears the operation list. Editing the selector, endpoint, credentials or environment removes stale completion choices. Ctrl-click a field in a raw query or press F12 with the caret on it to open documentation for its return type. The same controls open the named input type in a variable declaration, including types inside lists and non-null wrappers. With the current schema, use **Lint query**, **Describe**, **Complete**, or **Generate** to inspect types and build editable query text. For a selector such as `query.lookup`, **Generate** previews a query and **Use example** fills the query and required variables. Review them before **Apply query**. Subscriptions over a GraphQL-specific streaming protocol are outside this workflow.

## WebSocket and SSE

Each incoming WebSocket message can have up to 4,096 fragments. SSE expects HTTP 200. An event can contain up to 2 MiB of decoded data including line separators. HTTP 204 ends the stream without reconnecting. A decoding failure stops capture and keeps previously accepted events.

Choose **WebSocket** for `ws://` or `wss://`, or **SSE** for an HTTP(S) event stream. **Send** starts a live session. The live preview shows the latest 100 entries within 8 MiB. **Copy** on the live transcript includes all retained entries, even when the preview is paused or filtered. While viewing a history entry, **Copy** uses that entry. After capture, **Save file** also uses the full retained transcript. Retention is limited to 10,000 complete entries within 20 MiB. A leading JSON line reports the omitted count when older entries fall outside the limit. **Cancel** stops capture. A Windows suspend notification also cancels live streams in that window, including pending SSE reconnects. Captured entries remain available within the retention limits. Cancelled responses cannot supply template values. If a private send is cancelled or a result exceeds history capacity, older snapshots for that request and environment remain readable in History but cannot supply template values until a new response is recorded. Use **Send** to start a new session after resume.

If the endpoint or connection settings change during a WebSocket session, close the connection and start a new session before sending more messages. For WebSocket, the **Body** panel has separate **Message** and **Initial text** fields. **Initial text** goes out once on connection if filled in. Use **Message** with **Text**, **JSON** (validates the rendered text before queueing), **Binary** (Base64), or **Ping** during a live connection. Live messages render templates against the active request before validation. Changing the endpoint or environment requires a new connection for templated messages. A session that queues a private template result stays out of saved history. **Store message** adds the current message to this request's list of numbered buttons. Select a numbered button to recall the text into **Message**, then choose a send type when ready. To make a named copy, recall the original and choose **Duplicate message**. Edit the multiline text and choose **Update message** to replace the selected entry. **Remove message** requires the recalled text to be intact. These actions do not send messages. **Save** encrypts the list in the local profile, up to 32 entries per request, 2 MiB per entry and 4 MiB total. Reopening makes saved entries available for manual recall. Use **Close WS** to close the socket. **Export messages** prepares plaintext JSON Lines for Copy or Save file. Unnamed messages are strings and named entries are objects containing `name` and `value`. With the destination socket selected, open the file in **Import / Spec** and choose **WebSocket → Review messages**, then **Save messages** to merge unique entries without sending them.

WebSocket uses the shared Network settings with HTTP/1.1 Upgrade. Redirects are disabled for this handshake. To offer per-message DEFLATE, add `X-Insomnium-WebSocket-Compression: on` in Headers. The optional `X-Insomnium-WebSocket-Compression-Threshold: 1024` sets the minimum payload size in bytes. Both settings are consumed locally. The peer may decline compression. When enabled, the sender fragments data into frames of at most 16 KiB.

**Pause view** freezes the live preview while capture continues. Choose **Follow** to resume scrolling. After viewing history or another tab, the live preview returns without waiting for a new event. If a connection fails while a message is queued, the transcript retains its terminal status. The WebSocket transcript records sequence numbers and local flush acknowledgements. A successful flush does not confirm peer receipt. Set local headers `X-Insomnium-WebSocket-Queue-Timeout-Ms` and `X-Insomnium-WebSocket-Send-Timeout-Ms` to adjust the queue and in-flight limits (defaults 30,000 and 2,000 ms, range 10–60,000). Expired queued messages are skipped. A timed-out partial write closes the connection without replay.

SSE uses **Network** for connection settings. The optional local header `X-Insomnium-SSE-Idle-Timeout-Ms` limits idle reads to 50–300,000 ms. For SSE, make `reconnect=on` the first line of **Body** on a `GET` request to enable reconnection. Optional lines `max_reconnects=3` and `retry_ms=1000` show the defaults. The ranges are 1–10 reconnections and 50–30,000 ms between attempts. These lines configure the client locally. On EOF or a recoverable transport interruption, Insomnium reconnects within the same session and sends the last event ID as `Last-Event-ID` when available. An explicit `Last-Event-ID` header can supply the initial value. Server `retry:` events adjust the delay within the same bounds. HTTP 204 or **Cancel** ends the session.

## gRPC

Choose **gRPC** and use a URL of the form `https://host/package.Service/Method` or its cleartext `http://` equivalent. Leave **Params** blank or enter `reflection` to use server reflection for **Schema**, **Send** and **Live gRPC**. You can also enter inline `.proto`, a JSON map of relative proto filenames to contents, or a JSON envelope with `files` and policy options. **Schema** lists discovered methods and message types. Use **Headers** for metadata, with Base64 for `-bin` values.

In **Params**, **Proto folder** stages a replacement set of .proto files from a directory and its subdirectories. **Include folder** adds non-overlapping sources to the current set. Use **List sources** to select one file, then **Move earlier**, **Move later** or **Remove source** to stage an edit. The optional `sourceOrder` array lists each filename exactly once. Review compiles the sources locally with the active template values. Private inputs hide method details. **Apply sources** retains the original templates. **Clear sources** requires a second click and also clears the policy.

**ProtoJSON** is the default. **Legacy Long** selects `"jsonMode":"legacy"` and leaves **Body** intact. It accepts 64-bit values as decimal strings or objects with `low` and `high` words. Inline schemas return decimal strings. Reflection in this mode uses `{"reflection":true,"jsonMode":"legacy"}` and returns Long objects with an unsigned flag. Legacy mode also accepts Base64, arrays and indexed byte values and preserves simultaneously supplied oneof members. Reflected legacy maps return ordered key/value entries. Object input is also accepted. Saved legacy maps use object keys. Reflected Legacy accepts raw well-known message fields, including `type_url` and Base64 `value` for opaque Any messages. For reflected Legacy `google.protobuf.Value`, `{}` leaves the kind unset. Use `{"struct_value":{}}` for an empty Struct. ProtoJSON still treats `{}` as an empty Struct. JavaScript coercion, binary key spelling and well-known types can still differ.

Enter JSON in **Body**. Unary and server-streaming calls take one input object. Client-streaming and bidirectional calls take a finite array of up to 100 messages. Insomnium closes the input stream after sending that array. The policy envelope accepts explicit endpoints, pick-first, round-robin, and weighted round-robin balancing, per-method deadlines, message limits, and gzip or deflate compression. For a negotiated gzip response, the client combines all members of each message and enforces the receive limit on both the compressed message and the combined decoded bytes.

For an interactive client-streaming or bidirectional call, choose **Live gRPC** under **Body**. Enter one JSON object in the separate **One gRPC JSON message per commit** field and click **Commit** to queue it. The saved **Body** remains available for finite sends. Click **EOF** to close the input side and wait for the server, or **Cancel** to stop the call. Bidirectional responses appear as they arrive. **Live gRPC** keeps results out of saved history. To retain one call, choose **Live + history** twice and save the workspace. The history limit includes sent and received data. Private inputs and session credentials exclude the call from history. On a completed call, **Sent** shows a JSON array of the committed messages whose local writes were acknowledged. Use **Copy** or **Save view** for that array, and **Save file** for the received body. Cancellation and transport errors discard the sent array.

Interactive calls use a dedicated connection. Network reports completed local HTTP/2 writes in `outboundAcknowledged` and the flushed end of the request stream in `outboundEof`. These counters cannot confirm processing by the server. Live input accepts up to 100 commits, with a 2 MiB limit per entered or rendered message and a 20 MiB limit on both total input JSON and total encoded input. The configured gRPC message limits also apply. Streaming response capture stops at 100 messages or 20 MiB of JSON. The call uses the method deadline from **Params**, with a 20-second default. Live calls run once. Remove the method's `retryPolicy` or `hedgingPolicy` before starting one. The gRPC client reads `resolve` and `connect_to` from **Network** and keeps the original HTTP/2 authority and TLS hostname. HTTPS calls and reflection use current-user Windows ROOT certificates eligible for server authentication. Use absolute file paths for `ca_pem` and `crl_pem`, and `tls_min` or `tls_max` for 1.2 or 1.3. Use `identity_pem_for` or `identity_pfx_for` with the logical host and port, plus `identity_pfx_password_for` if needed. Each call snapshots the selected identities and trust settings. Changing trust, revocation data, TLS bounds or the selected certificate chain prevents reuse of the previous channel. It connects directly by default. To use HTTP CONNECT, specify `proxy=http://host:port` with optional Basic credentials, `no_proxy` or `proxy_bypass` exclusions and exact `proxy_bypass_for` rules. Use `proxy=off` to override a session proxy. gRPC does not read system proxies. Proxy credentials are confined to CONNECT and connection reuse accounts for credential changes. Clear other request overrides and **Signing** before a call. Use the gRPC policy envelope for other transport options. The client waits for the initial HTTP/2 SETTINGS exchange and requires ALPN h2 for TLS.

For two local endpoints serving the same schema, set the request URL to `http://127.0.0.1:50051/example.Echo/Say`, put `{"text":"hello"}` in **Body**, and paste this envelope in **Params**.

```json
{
  "files": {
    "echo.proto": "syntax = \"proto3\"; package example; message EchoMessage { string text = 1; } service Echo { rpc Say(EchoMessage) returns (EchoMessage); }"
  },
  "endpoints": ["http://127.0.0.1:50051", "http://127.0.0.1:50052"],
  "serviceConfig": {
    "loadBalancingConfig": [
      {
        "outlier_detection": {
          "childPolicy": [{"round_robin": {}}],
          "consecutiveFailureThreshold": 3,
          "baseEjectionTime": "30s",
          "maxEjectionPercent": 50
        }
      }
    ],
    "retryThrottling": {"maxTokens": 10, "tokenRatio": 0.5},
    "methodConfig": [
      {
        "name": [{"service": "example.Echo", "method": "Say"}],
        "timeout": "5s",
        "retryPolicy": {
          "maxAttempts": 3,
          "initialBackoff": "0.1s",
          "maxBackoff": "1s",
          "backoffMultiplier": 2,
          "retryableStatusCodes": ["UNAVAILABLE"]
        }
      }
    ]
  }
}
```

A unary method can opt into a `hedgingPolicy` such as `{"maxAttempts":3,"hedgingDelay":"0.2s","nonFatalStatusCodes":["UNAVAILABLE"]}` in place of `retryPolicy`. Use this only for calls that can safely execute more than once. At most five attempts share a deadline. The first committed response cancels competing attempts.

Unary and non-live server-streaming retries require an explicit `retryPolicy`. Server-streaming retries stop when initial response headers arrive. Use them only for operations you can safely replay. The active request’s per-origin, per-service retry budget suppresses further attempts at half capacity or below and refills on success. Consecutive connection or eligible RPC failures can temporarily eject an endpoint. The policy always keeps at least one route eligible. Authorization and custom metadata require all endpoints to match the request URL origin, so leave those fields empty for this two-port example. Network details show attempts, retry tokens, and ejected endpoints.

Unary calls reserve up to 1 MiB of framed request bytes for retries and hedging, with a shared 16 MiB limit. When a reservation fails, the original attempt still runs and Network reports `replayDisabled`. The session reuses up to 32 ready HTTP/2 connections. Reuse requires the same request, configuration, authority and dial route. After 60 seconds idle, connections stop being eligible for reuse. A background sweep checks for expired connections every 15 seconds. The Network details indicate reuse. The gRPC transport uses explicit endpoints and consecutive-failure ejection. The `weighted_round_robin` policy uses per-call ORCA load metrics after the blackout period when at least two fresh reports are available. Otherwise it uses configured endpoint weights. Set `enableOobLoadReport` to true to sample eligible endpoints during calls. Samples respect `oobReportingPeriod` and stop when the call ends. Network shows the accepted report count and last outcome per endpoint under `orcaOob`. Set `dnsEndpoints` to true to refresh up to 16 A/AAAA members for the original hostname while retaining the original HTTP authority and TLS server name. Explicit endpoints and matching manual routes take precedence. An empty or failed lookup stops dispatch. No idle subscription runs. Up to eight nested `outlier_detection` wrappers can enclose a single balancing policy. Each layer keeps independent counters and ejection deadlines. A route remains unavailable while any layer excludes it. All layers together keep at least one endpoint eligible. Network details show the outer policy in `outlierDetection`, and add `outlierLayers` and `aggregateEjected` for nested policies. Replacing the request owner or changing the DNS membership starts fresh policy state. Each wrapper supports `failurePercentageEjection` and `successRateEjection`. It evaluates active sampling intervals using `minimumHosts` and `requestVolume`. The ejection cap always preserves at least one eligible route. Network details list ejection reasons. To opt into DNS TXT service config for a fully qualified hostname, set `dnsServiceConfig` to true in the gRPC envelope and omit `serviceConfig`. This asks the Windows DNS resolver for `_grpc_config.<hostname>.`. An explicit `serviceConfig`, including an empty object, suppresses discovery. The lookup has a three-second budget within the schema deadline. The first matching Rust client language, hostname and percentage choice supplies the supported service policy. Invalid or unavailable records leave the built-in defaults active. Check `dnsServiceConfig` in Network for the source or fallback reason. DNS policy cannot set endpoints or credentials.

## Import, export and API design

Drop a local collection folder into the window to open it, or drop one supported UTF-8 import file to review its contents in **Import / Spec**. Windows drops accept Copy only. Network paths and linked directories are refused. Review the replacement before applying it. Cancelling the read or dropping unreadable input keeps the previous review.

**Import / Spec** accepts supported cURL commands, HAR, Postman and Hoppscotch collections, OpenAPI JSON/YAML, and inline WSDL. Choose **Open file** or paste text. The source stays in the editor when switching sections. Under **Requests**, choose **Review requests**, check the destinations and paginated preview, then choose **Import requests**. Open a Postman environment file to review it directly, or paste JSON and choose **Environment → Review variables**. The review reads public Postman variables and skips disabled entries and secrets. **Import as** accepts a new name, an existing environment or Base. **View changes** compares new and changed values and lets you edit incoming names and values. **Keep existing values** preserves matching keys. Rename an incoming key to keep both, or select **Update all** to replace matching values. Choose **Import**, then **Undo** in Environment to restore the previous state before switching requests or editing imported values. Imported scripts and hooks are inert. For a Postman collection, choose **Tests → List tests**, select a script and review the loaded code in **Scripts**. Applying a Postman import adds the collection, enclosing folder and request scripts to each applicable request’s **Scripts** tab. The scripts are saved in request YAML. Each runs separately on explicit confirmation, including any marked disabled. Verify request references before running it. An imported request may have a new ID.

With `-G`, cURL data takes precedence over `--url-query`. GraphQL GET exports use the same form encoding and field order as **Send**.

For a named `-T` upload, a directory URL without a nonempty query receives the encoded filename before the fragment. The cURL importer handles POSIX and generated PowerShell quoting, UTF-8 ANSI-C strings, GET and HEAD switches, inline credentials, literal cookies, JSON, URL-encoded data, and inline form fields with headers and transfer encoders. Use **Requests → Supporting files → cURL files** after entering a command such as `curl -K opts.txt` or `curl -T payload.bin https://example.org/upload`. Select the referenced files together by basename (up to 32 files and 20 MiB total). For stdin, select one file. UTF-8 config files accept one option per line with double-quoted or single-token values. Nested configs and template expressions in selected configs or header files are rejected. Selected body files containing template expressions use binary mode after cURL data processing. Binary input cannot be combined with other data or moved to a GET query. The preview displays stored field sizes, including Base64 overhead. Review before importing. Imported bodies can include the selected bytes. A single Netscape cookie file supplied with `-b cookies.txt` provides a temporary cookie jar for one concrete request origin. Use `-j` to skip session cookies. The file replaces the collection jar for that call and is excluded from profile saves. File cookies stay with the original request and are dropped when moving it to another collection. Copies and exported commands omit them. Choose **Drop file cookies** in **Request options** to use collection cookies again or before sending over a different protocol than HTTP or GraphQL.

URL ranges and lists expand to at most 10,000 requests within a 32 MiB expansion budget. Use `--globoff` for literal brackets. Redirects are disabled for imported commands by default. `-L` allows up to 50 same-origin redirects unless limited with `--max-redirs`. The overrides apply for this session. Supported timeout, proxy, DNS, IP version, HTTP version, TLS version, compression and redirect flags become session-only Network overrides. Import and export map `--connect-timeout`, `--max-filesize`, `--retry` and `--retry-delay` to `connect_timeout_ms`, `max_response_bytes`, `retry` and `retry_delay_ms`. Use `--path-as-is` only when the URL parser preserves the literal path. Review the retry count before sending a request that can change data. Interactive Send allows 0–10 retries on timeouts or HTTP 408, 429, 500, 502, 503, 504, 522 and 524. A zero delay selects exponential backoff. Retry-After can extend the wait within the total timeout. Signing, proxy challenges, CONNECT, exact header routing, scripts and suites cannot opt into these retries. **cURL** and **PowerShell** can export literal multipart fields with filenames, MIME types, headers and transfer encoders. For non-ASCII bodies or multipart fields, binary data, embedded NULs, large bodies and multipart content that needs exact byte serialization, export generates a script that streams the body to curl. Use PowerShell 7 or a shell with `base64 -d`. The serialized body limit is 20 MiB including multipart framing. These scripts are for execution in the designated shell and cannot be pasted back as plain curl imports.

OpenAPI import accepts Basic, Bearer and API key security. If every required alternative uses an unsupported scheme, import stops with an error. An explicit anonymous alternative or an empty operation security list allows an unauthenticated request.

**Spec → Format spec** reformats supported OpenAPI JSON or YAML up to 4 MiB in the editor. For YAML with comments, anchors, aliases or directives, formatting preserves layout and cleans up line endings only when parsed values and key order stay unchanged. Import review runs in the background and can be cancelled. OpenAPI generation limits combined request fields to 32 MiB. **Structural** selects the default lint rules. Switch to **Recommended** to check operation IDs, summaries and documented success or default responses too. Editing the document while a check runs discards the stale result. **Lint** checks OpenAPI structure, path bindings, duplicate parameters and local references for up to 4,096 detailed operations across paths and webhooks. It follows nested schemas in parameters, request bodies, responses, media types and response headers. Recursive schemas are allowed. Per operation, lint limits schema traversal to 96 levels and 4,096 nodes, and checks up to 4,096 distinct response and header objects combined. Swagger 2 body samples use the operation’s `consumes` list before the document default. Supported formats include JSON, serialized text or XML, and binary bytes. Import supports OpenAPI 3.2 serialized examples and local media type references. The importer expands supported server variables, handles scalar deepObject values and OpenAPI 3.2 cookie and querystring parameters, generates multipart, binary and form examples and resolves supported local schema combinations, including named and local-pointer discriminator mappings and OpenAPI 3.2 `defaultMapping`. Other sample requests can use OpenAPI 3.2 `QUERY` and exact-case custom methods. Inline WSDL generates editable SOAP 1.1/1.2 document or RPC envelopes and typed samples. Nested encoded arrays honor the outer accessor’s name, namespace and occurrence limits. SOAP samples include supported bound SOAP headers. **Supporting files → Add refs** combines the open document with explicitly selected OpenAPI JSON/YAML references (including document-scoped schema anchors for 3.1 and 3.2) or WSDL/XSD imports and includes. Use relative basenames. Review the combined document before importing. Local XSD redefinitions can extend or restrict selected simple and complex types, groups and attribute groups. Cross-namespace WSDL imports use a scoped Insomnium editor bundle. Generated SOAP requests remain ordinary HTTP requests. Selected XSD override chains support same-namespace and chameleon schemas. Required `xs:any` samples support explicit `skip` and `lax` processing with namespace constraints. Strict wildcards and exclusion lists require a concrete declaration. An outer override can replace a redefined component in the selected schema chain. Selected files accept empty, `.` and `./` XML base values only. Redefinitions of other components still apply. Remote references are refused. Lint does not provide full schema validation. **cURL** and **PowerShell** copy commands for the current request with supported Network overrides, including scoped resolve and connect-to routes. Commands resolve public variables from the active environment. Requests that depend on private variables, session inputs, session credentials or response data cannot be copied as commands. Generated commands disable implicit curl configuration. Review destination routing before sharing.

For HAR 1.2 JSON, **Requests** adds requests only. Choose **HAR → Review HAR** to include captured text or Base64 responses with their requests. Confirm with **Add requests and history** and choose **Save** to retain them. The importer omits response cookies and sensitive response headers. Requests and bodies may still contain private data. A missing capture stays out of history unless the response is known to have an empty body. History capacity is checked before applying the import.

Hoppscotch imports preserve disabled request headers and parameters. URL-encoded forms keep disabled fields from HAR, Postman and Hoppscotch imports. When Postman or HAR query rows or HAR form fields include disabled entries alongside raw text, their names, values and positions must agree. The importer keeps the original encoding and rejects conflicting rows. Explicitly empty HAR form text stays empty.

Postman and Hoppscotch imports reject non-boolean activation flags on request fields and authentication. Unsupported active authentication types and unknown API key destinations stop the import before review. In Postman, disabling inherited authentication prevents the parent credentials from being applied.

Postman form data preserves ordered text fields, repeated keys, disabled rows and per-part content types. For multipart uploads or a binary file body, paste or open the collection JSON, choose **Postman files**, select the referenced files and review before **Import**. Only the files selected in the dialog are read. Match exact filenames, with at most 32 selected files and 20 MiB of referenced data across the import. Multiple paths with the same filename, unused selections and unsupported authentication types are rejected. File bytes become part of the saved request.

## Runner and sandboxed scripts

Open **Search commands** (Ctrl+K) and choose **Runner**. Choose **Functional** or **Performance**, pick a collection and check the requests to include. Drag a row or use the arrows to change the execution order. Set iterations and optionally load a CSV. Review the send count before confirming. By default the Runner checks eligible HTTP and GraphQL requests once for a 2xx response.

### Functional runs

**Run** starts a single k6 virtual user and checks HTTP status in order. The app resolves each step after the preceding response, so later steps can use its data. Public requests go directly through k6. For private data, credentials, signing, files and custom network settings, the native HTTP client sends the request and k6 checks its status.

### Request chaining

1. Send **Login**. Right-click a JSON key, value or response header and choose **Save as variable…**. Check the suggested name and source, then choose **Save variable**. Confirm before replacing an existing name. The current value is available immediately. The app adds the rule under **Scripts → Request chaining**. You can also enter one mapping per line there. For example, use `token = $.access_token`, `orderId = $.items[0].id`, `trace = header:X-Trace` or `code = status`.
2. Type `{{` in the next request to see available names. Select a suggestion or press Enter. For example, set **Headers → Authorization** to `Bearer {{token}}` or use `/orders/{{orderId}}` in the URL. The method and destination origin must stay fixed.
3. Click **Send** on Login, then **Send** on the next request. Session values stay in memory for this collection and environment until **Clear outputs**, a workspace switch or exit. Sending a producer clears its previous outputs before the new response arrives. Only successful 2xx responses supply values. The source response and requests consuming these values stay out of history.
4. Alternatively, put Login first in **Runner**. Each iteration, CSV row and virtual user starts with fresh outputs. The Runner uses the configured expected HTTP status. Missing outputs stop the chain. A Functional retry refreshes the outputs it needs. Chained Performance runs use native dispatch under k6 and cannot be exported as an HTTP-only script.

YAML stores the mappings only. Use up to 32 mappings per request, 128 values and 64 KiB per chain. Keep output names distinct from CSV columns and private variables. Use nonempty single-line values. JSON extraction supports bodies up to 2 MiB.

When any selected request has tests, the primary action becomes **Run + tests**. Open **Advanced settings** for **Status only**, custom filters or order. Write JavaScript in each request’s **Scripts** tab. Changing scope replaces collection, folder, request and order filters while keeping rounds and expected status. The suite takes a snapshot of explicitly bound session inputs. A binding still requires the same request ID and destination URL. Scripts do not receive these bindings.

Watch progress on the results screen or switch tabs while the run continues. Expand a step to inspect its request, response and test details when available. **Failed only** filters the list. On a failed Functional row, **Open request** jumps to the editor. **Retry** repeats that row with its prerequisites. Unchanged plain HTTP GET and HEAD steps can run immediately. Edits and potentially side-effecting requests require review. **Rerun failed** previews failed steps and the earlier requests needed to produce their inputs, with original iterations and CSV rows. Review before confirming because requests can repeat writes. Unattempted steps stay out. Changed requests or settings require a new run. Choose **Run again** for the same plan or **Edit run** to change it.

**Stop** cancels an active run. A partial functional report includes finished steps and the unfinished count. **Recent runs** opens previous reports. Save the workspace to retain history. **Export report** writes a text report without live previews.

Use **Advanced settings** for filters such as the following.

```text
collection=Default
folder=Examples
request=List items
iterations=2
status=200
```

### Performance runs with Grafana k6

Choose **Performance** and pick **Try once** (one user), **Concurrent** (ten users starting together) or **Repeated load** (25 users running 25 times each). **Custom** lets you adjust users and runs per user. Each user runs every selected request in order for each CSV row. Two requests × two rows × five users × one run means 20 sends. Check the total before confirming. Performance allows 1–100 users, 1–100 runs per user and up to 1,000,000 sends. The scenario stops after ten minutes and reports unfinished checks.

**Advanced settings → Save k6 script** exports an HTTP-only script with public data. The app refuses to export credentials or private values. Saved JavaScript tests run inside Insomnium only. **Run performance test** generates and runs it locally in the background after confirmation. Use only endpoints you have permission to load test. Results show latency, throughput, HTTP errors and per-request checks. **Stop** terminates the run.

Performance automatically uses each request’s **Headers → Authorization** and saved JavaScript tests. Explicit Authorization headers take precedence. OAuth and netrc sessions must still be valid. CSV rows cannot change the destination origin of an authenticated request. Redirects are disabled. For Signing, binary and multipart uploads, file cookies and custom network settings, k6 schedules the load through a temporary loopback listener. The app sends the approved requests through its native HTTP client, including the original file bytes and a fresh signature per send. These timings include local dispatch and signing. Credentials and attachment contents stay out of exported scripts.

For saved assertions, the app sends the response, public environment and current CSV row to a separate k6 AppContainer without network access. Up to 64 samples share a batch, grouped by request, with a separate virtual user per response. Missing responses or combined headers and body over 512 KiB fail the test. Reports distinguish HTTP failures from failed assertions. End-to-end throughput includes setup and assertions.

### Run a collection with CSV data

Define public variables in the collection. Use **CSV template** for headers shared by the selected collections. Under **Test data**, click **Choose CSV** to preview a UTF-8 file with matching column names. For example, use `{{userId}}` in a URL and supply the following file.

```csv
userId
1042
1043
```

Each round runs the selected requests in order for every row. Each row starts with fresh response history and overrides the matching variables for this run only. The CSV stays in memory until removed or the workspace closes. Use only trusted data and scripts. All targeted collections must declare the columns. Private variables cannot be replaced. Limits are 4 MiB, 128 columns, 1,000 data rows and 1,000 planned sends in Functional mode. Values are literal single-line strings.

In **Scripts**, save a separate test per request.

```js
pm.test("Matches the selected user", () => {
  const id = pm.iterationData.get("userId");
  pm.expect(pm.response.json().userId).to.equal(Number(id));
});
```

The **Results** tab groups results by row and request. **Text** shows the full report in plain text. Up to 50 named tests can run per response. Use short literal names in `pm.test` to see them in the report. Dynamic names display as numbered tests to keep response data out of history.

For response assertions, review the scripts in the selected scope, choose **Run + tests** and confirm. Each request runs its own saved JavaScript on its fresh response, with the request’s public environment and a 512 KiB limit for headers and body. The app validates scripts before sending. A scripted step must meet the expected HTTP status and pass at least one assertion with no failures. Only the report enters workspace history. The report omits logs, response values and exception text.

Collection and folder filters match exactly. `request` takes an exact name or request ID. To set the send order, replace the request line with `order=["Login","List items","Get details"]`. Each step must resolve to exactly one eligible request after filtering. Repeated steps run again in the specified position. The complete sequence is checked before the first send. The Functional suite accepts 1–100 iterations, sends at most 1,000 requests, and can assert an exact HTTP status or `2xx`. Each send uses the merged **Network** settings and the request's session **Signing** settings.

Use JavaScript for assertions only. Read public variables with `pm.environment.get` or `pm.variables.get`. Network calls and variable writes are unavailable. Use ordered requests and output mappings to pass data.

```javascript
pm.test("Order created", () => {
  pm.expect(pm.response.code).to.equal(201);
  pm.expect(pm.response.json().id).to.be.a("string");
});
```

Script results appear under **Test Results**. Select **JSON** or **Body** to return to the response. **Run script** does not supply a recorded response. To test the last recorded HTTP or GraphQL response, select its request and environment and confirm **Run with response**. This shares the stored status, headers, body and elapsed time with the script. The combined headers and body must fit within 512 KiB. A failed or cancelled latest record prevents fallback. The script can use `pm.response.code`, `status`, `responseTime`, `text()`, `json()`, `headers.get/has`, `to.have.status()` and `to.have.header()`. The runner does not resend the original request for these assertions.

The Chai-compatible assertion subset includes strict and deep equality, numeric comparisons, type and length checks, regex matching and object inclusion. Each evaluated assertion counts separately.

The Windows AppContainer enforces a 128 MiB job memory limit, 5 seconds of CPU time and 20 seconds of wall time. Third-party modules are unavailable.

## Workspace Git

Open the workspace menu in the title bar. **New workspace** needs only a name. Select **Create workspace** to start editing a Default collection. Insomnium creates a fresh folder under `workspaces` in your local profile. **Advanced options** lets you choose a different folder or **Initialize Git** for local version history. Cancelling initialization can leave the new YAML on disk.

To join a team, choose **Open from Git**. Choose **Sign in with GitHub** or **Sign in with GitLab**. GitHub offers saved accounts and starts sign-in if there are none. GitLab offers a saved account or a sign-in prompt. Choose a repository and select **Open workspace**. GitLab needs a token with API read access and permission to read the repository. Alternatively, use **Git URL** with a credential-free HTTPS URL or absolute local repository path and select **Clone and open**. The app uses the repository’s default branch and remembers the workspace. If its folder already exists, open that workspace or choose a different empty folder.

For the current workspace, click **Set up Git** in the bottom-left corner. Choose **Initialize Git Repository** for local version history, or choose **Connect to GitHub**, **Connect to GitLab** or **Connect with Git URL** for team access. An existing local repository offers **Set up team sync**. Connecting unbound collections copies public YAML into an empty folder and preserves the originals. Each connected folder gets a separate profile. Choose **Local workspace** in the workspace switcher to return to the originals. Press Esc or click outside to dismiss the menu.

Choose a repository or enter a credential-free HTTPS URL or absolute local repository path and select **Check repository**. The check verifies read access and lists up to 512 branches, with the default first. If available, choose a remote branch before **Connect**. Connecting sets the remote and upstream without checking out files or publishing commits. The first push still requires write permission. To open a separate project, choose **Clone from Git** on Home or **Open from Git** in Workspaces.

Click the branch in the footer to see changes, switch branches, review a file or open **History**. The menu previews up to 50 changes. **Commit all (N)** saves all N workspace changes locally. Use **View all changes** to review the full list. The adjacent arrow offers **Commit all (N) & Push**. You can also choose **Push** or **Pull** separately. These actions use the displayed repository, even if a remote override is set in Advanced. **Refresh** explicitly checks for team updates, including when automatic checks are off. The gear opens Workspace Git settings for repository, account, update checks and disconnection. One repository and active branch cover every collection in the workspace. The root `workspace.yaml` lists direct child folders, for example `collections: [Alpha, Beta]`. Each contains `collection.yaml` and its requests.

Edits save locally. In a connected workspace, open the Git menu in the footer and select **Sync now** to share and receive changes. Select **View all changes** to review **Your changes**, versions **Ready to share** and **Team changes**. Click a row to see the changed sections. **Show all sections** also exposes unchanged fields and YAML. Choose **Show changed sections** to return. **Discard changes…** requires confirmation. Choose **Sync now** to save a version, fetch team updates, combine changes and share the result. Sync includes all pages of the review, with 50 entries per page. A local-only repository offers **Save version**.

The app suggests a message automatically. Choose **Edit message** to customize it. If your Git author name or email is missing, Insomnium supplies the missing value from `Insomnium <local@insomnium.invalid>` for that operation without changing Git settings. Configure Git before sharing if you need team attribution.

- **Synced** means the latest comparison found no pending changes. **Sync** shows edits to share, and **Updates** shows incoming changes when there are no local edits.
- **Offline** means the app could not reach or read the team repository. Continue working on this device. Check the connection and account, then retry **Sync now**. A failed transfer can leave a local version. An interrupted operation may require **Advanced → Recovery**.
- Sync pauses for conflicts. Compare **Yours** and **Team**, choose **Mine** or **Team** for the entire set and press **Sync** to apply the reviewed files, finish the merge and resume sync. No side is preselected. Check deletions before proceeding.
- **Advanced** opens individual file review, including YAML, field selection and manual resolution. For more than 50 conflicts, use the individual file controls.

Open **Advanced** for branch selection, history, manual Git commands and recovery. Creating a branch does not switch to it. **Workspace Git** shows the repository and account, or indicates that Git manages the account. Local folders need no sign-in. Expand **Advanced** to manage the remote, account, suggested messages and automatic update checks. Checks run when opening a workspace and when returning to the review after a minute. They do not publish work. **Disconnect Git** keeps files, history and remote configuration on disk. Reconnect from the same workspace settings. Credentials use the system helper. SSH and force push are unsupported.

## Windows integration and portable release

The app uses native Windows file dialogs for **Open**, **Attach**, and **Browse**, clipboard copy, and the default browser for OAuth. Use **Insomnium menu** at the top left with Enter or Space, Tab to select a command and Escape to close the menu. From **Request options**, choose **Open URL** twice to confirm opening the current literal HTTPS address, including its path and query, in the default browser. The action refuses URLs with embedded credentials and reports whether Windows accepted the browser request. Choose **Nocturne**, **Dark** or **Light** in **Settings**. Save the workspace to retain window geometry, display identity, tabs, theme, zoom and editor width. Windows restores a saved window using the target monitor’s scale. When the saved display is unavailable or the bounds no longer fit, startup centers the window on the primary display. Use **Settings → About** for the version and project license.

### Build offline from verified vendor sources

Use stable Rust and PowerShell 7. The build and release tools use Cargo. The Runner uses the bundled k6 executable. Initial preparation needs every locked crates.io archive and its sparse index record in the local Cargo cache, including platform-specific packages in `Cargo.lock`. On a connected preparation machine, `cargo +stable fetch --locked` and `cargo +stable fetch --locked --manifest-path tools/Cargo.toml` populate the application and tool caches ahead of time.

```powershell
cargo +stable run --locked --offline --release --manifest-path tools/Cargo.toml -- vendor
cargo +stable run --locked --offline --release --manifest-path tools/Cargo.toml -- release
cargo +stable run --locked --offline --release --manifest-path tools/Cargo.toml -- notices --vendor
```

The `release` command verifies the vendor tree and builds with a temporary copy of GPUI 0.2.2. The [Windows adjustment](tools/src/release.rs) selects WARP when requested and reuses the Direct3D device that passed the adapter check. For a debug build with the same switch, run `cargo +stable run --locked --manifest-path tools/Cargo.toml -- dev` with GPUI cached and `GPUI_FXC_PATH` set. Plain Cargo builds use upstream GPUI without the renderer switch. The release tool removes its temporary copy after the build.

The tool stages Cargo in an isolated directory under `target` and prepares `target/locked-vendor` with the vendor sources and the corresponding locked archives. The archives let `--check` verify each file against `Cargo.lock`, including when a vendored checksum manifest has also changed. Preparation reuses an existing tree after verification and stops on mismatch. Git and alternate registries are outside this workflow.

To build elsewhere, include the locked tool dependencies in the offline Cargo cache and keep the entire `target/locked-vendor` tree beside the same locked source checkout. Set `GPUI_FXC_PATH` on the offline build machine as above. By default, the notice generator reads published license files from the local Cargo cache. Use `--vendor` for dependency metadata from the verified source tree. Generic license supplements may still depend on local reference text.

### Package the executable and notices

The portable command downloads the pinned Grafana k6 archive and license over HTTPS, verifies the SHA-256 digests and stages them alongside the app. The Cargo build itself remains offline. To package a Windows x64 build using the local Cargo cache, set `GPUI_FXC_PATH` as above and run:

```powershell
cargo +stable fmt --all --check
$stage = Join-Path 'target' ('insomnium-package-' + [guid]::NewGuid().ToString('N'))
cargo +stable run --locked --offline --release --manifest-path tools/Cargo.toml -- portable $stage
if ($LASTEXITCODE) { throw 'Portable build failed' }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath 'insomnium-windows-x64.zip'
```

The executable requires Windows x64 with the system ICU library (`icuuc.dll`) and the x64 Microsoft Visual C++ v14 runtime (`VCRUNTIME140.dll`). [Windows ICU documentation](https://learn.microsoft.com/en-us/windows/win32/intl/international-components-for-unicode--icu-) · [Microsoft Visual C++ Redistributable downloads](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist/)

Extract the complete archive and run `insomnium.exe`. For a self-contained profile, run `insomnium.exe --portable` from a writable location. This places the local profile, its backup and encrypted history in `profile` beside the executable. Opened collections stay in their selected folders. The encrypted data and saved Auth are tied to your Windows login. Install Git for Windows on PATH for Git actions. The portable package includes `k6.exe` and `K6-LICENSE.md`.

Generate notices after restoring locked dependencies and building the release. The Windows app uses native window chrome and excludes the optional GPUI Component SVG bundle. The notices include the verified upstream Public Suffix List, packaged rules and generated Rust source as UTF-8 sections with exact byte lengths. The generator runs offline against the Windows x64 Cargo dependency graph, includes packaged license files, and labels separately any verified generic SPDX references from the local Cargo cache or Rust toolchain. `THIRD_PARTY_NOTICES_MISSING.txt` lists gaps that still need package-specific review. Before upload, Windows CI checks isolated startup and shutdown with an empty profile and a populated profile with offscreen geometry. The Windows CI artifact includes `SHA256SUMS.txt` with SHA-256 checksums for the executable and accompanying files. Use `Get-FileHash -Algorithm SHA256 .\insomnium.exe` to compare the extracted executable with its entry. Installer creation, signing, and distribution qualification are outside this build workflow.
