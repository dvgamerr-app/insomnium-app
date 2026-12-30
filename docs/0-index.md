# แผนสร้าง Insomnium ใหม่บน Windows

สร้าง desktop API client แบบ local-first ด้วย Rust และ GPUI เรียงงานตาม dependency ด้านล่าง ทุกข้อเป็นงานของแอปใหม่ ใช้ข้อมูลและผลลัพธ์ของ Insomnium เดิมเป็นเกณฑ์เทียบ

## 01 · โครงแอปและการทำงานบน Windows

- สร้าง executable ด้วย Cargo เปิดหน้าต่าง GPUI และเข้าถึง workspace ได้ด้วยโปรไฟล์ Windows ของแอป เตรียม native event loop สำหรับงาน background, progress, cancel, timeout และ shutdown แยก UI state, domain, IO และ persistence ด้วย Rust types
- ให้ UI, rendering และ platform integrations ทำงานแบบ native ตรงผ่าน GPUI/Rust แล้วถอด ระบบหน้าจอและคำสั่ง IPC เดิม, assets และ build dependencies ของ desktop stack เดิมออก เรียก JS เฉพาะกรณีที่สัญญา built-in ต้องรัน JS จริง ใช้ Rust และ Cargo สำหรับเครื่องมือ build, CI และ release และใช้ Grafana k6 2.4.0 สำหรับ Runner ตามหมวด 12
- ตรวจเปิดโปรแกรมด้วยโปรไฟล์ว่างและโปรไฟล์ที่มีข้อมูล เกิด startup หรือ resource error แล้วแจ้งข้อความที่แก้ไขได้ ทดสอบปิดหน้าต่างระหว่างงาน บันทึกและ drain งานที่เป็นเจ้าของก่อนออก
- ขอบเขตคือ Windows, built-in features และ endpoint/Git remote ที่ผู้ใช้เลือกเอง ระบบทำงานได้โดยไม่ใช้บัญชี cloud, telemetry หรือ background sync งาน installer, signing และ VM qualification อยู่กับเจ้าของ

## 02 · ข้อมูลในเครื่องและการกู้คืน

- เปิดหลาย collection จากโฟลเดอร์ลูกโดยตรงที่ระบุใน workspace.yaml เช่น `collections: [Alpha, Beta]` ใช้ collection.yaml ระบุ UUID และลำดับ แยกไฟล์ request, folder.yaml และ environments ใช้โปรไฟล์ในเครื่องตามโฟลเดอร์ workspace เพื่อรักษา ID และแท็บเมื่อเปิดใหม่ บันทึกอัตโนมัติ ตรวจการแก้จากภายนอก ป้องกันการเขียนทับเมื่อไฟล์เปลี่ยน และเก็บข้อมูลส่วนตัวกับประวัติแยกจาก Git
- เขียนลำดับเดียวด้วย atomic replacement, backup ที่ตรวจแล้ว, exact-base/generation checks และ journal สำหรับ transition จัดการ import/assets/cookies แบบ transaction ปิดโปรแกรมหลัง acknowledged save แล้วเปิดใหม่ต้องได้ข้อมูลเดิมครบ การเขียนถูกขัดจังหวะ, disk full, primary หายหรือเสีย และ journal ค้างต้องรักษาต้นฉบับ ให้ตรวจ identity และเลือก backup ก่อน restore
- ทดสอบ Cancel, delete, workspace replacement, refresh และ reopen รวมกรณีสร้าง owner ด้วย ID เดิม callback, picker, network, storage และ child process จากรอบก่อนหมดสิทธิ์แก้ข้อมูล ต้องหยุดและ drain ทรัพยากรจริง เมื่อ restore history/dialog state ต้องไม่เล่น request หรือ script ซ้ำ
- แยก Secret/private environment values, credentials, token/cache, private keys และ paths จาก portable export, Git และ logs ให้แสดงข้อมูลที่ปลอดภัยกับ fixture สำหรับตรวจรับ

## 03 · Workspace และ editor

- รักษาโครง Insomnium มี collection sidebar, request tabs, request/response split, history, environment picker และ settings แสดงชื่อ workspace ในแถบบนและใช้เปิดตัวเลือก workspace เปิดเครื่องมือ collection ผ่าน ••• และใช้ปุ่ม Workspace Git จุดเดียวในแถบล่าง สร้าง shared controls และ design tokens สำหรับ Nocturne, light/dark, field label/validation/disabled/loading, keyboard traversal, focus restore และ screen-reader names ใช้กับทั้งแอป
- สร้าง แก้ชื่อ ย้าย เรียง ลบ ค้นหา และ Duplicate collection/folder/request พับ tree ลึก, pin, filter แยก collection และคืนแท็บ/ตัวเลือกเดิม Duplication ต้องให้ IDs ใหม่และ remap ลูกหรือ saved payloads; ยกเลิก Delete เก็บข้อมูลและงานที่กำลังทำ
- ใช้ editor primitives ร่วมกันสำหรับ URL/query, headers, code, body, env, schema และ response รองรับ selection, format, completion, template picker, clipboard และ read-only history ตรวจขนาด 1440/900/760, dark/light, splitter resize, zoom/DPI หลายจอและ Windows keyboard ให้ layout เลื่อนอ่านได้ ปุ่มหลักเข้าถึงได้และ focus ยังอยู่ใน owner เดิม งานปรับ UX เพิ่มเติมตามหลัง parity

## 04 · HTTP, request body และ response

- ส่ง method มาตรฐานและ custom token, URL/fragment/query/headers ตามลำดับและ bytes ที่เตรียมไว้ รองรับ params, duplicate names, empty/raw/already-encoded values, disabled rows และ query ที่สร้างจาก OpenAPI จุดแทรกต้องคงเดิมและสลับลำดับ manual/generated ได้ ทดสอบ echo wire สำหรับ URL edit, bulk edit, import/export และ reopen
- Body modes ครอบคลุม none, text, JSON, XML, URL-encoded, multipart, binary/file, GraphQL และ raw upload รักษา MIME, field order, duplicate fields, filename, per-part headers/encoder, Unicode และ NUL ตาม mode ปฏิเสธ malformed input หรือไฟล์หายก่อนส่ง ใช้เฉพาะไฟล์ที่ผู้ใช้เลือก
- แสดง status, protocol, timing, headers, peer/network diagnostics, body และ history ต่อ request รวม error/Cancel/timeout ไม่รับผลจาก request ที่สิ้นสิทธิ์ รักษาการส่งเบื้องหลังเมื่อเปลี่ยนแท็บใน owner เดิม
- รองรับ Pretty/Raw, JSON filter, XML formatter/XPath พร้อม namespace, HTML preview แบบ inert/sandboxed, CSV, image, audio, PDF และ multipart รวม encoding และ charset เดิม, MIME inference, transfer decoding และชื่อ download ทั้ง Unicode/invalid separators/no filename ทดสอบ clip/truncation ที่ไม่ตัด UTF-16 pair, full Copy/Save และ reopen แยก preview จำกัดจาก payload เต็ม Save แบบ atomic, cancel/duplicate-click guard และ feedback เฉพาะเจ้าของ

## 05 · Transport, cookies, proxy และ TLS

- รองรับ HTTP version/ALPN, compression และ explicit suppression, request/global timeout/redirect/network settings, resolve/connect-to, IP preference และ proxy bypass incl NO_PROXY บันทึก redirect timeline ตรวจ method/body rewrite, จำกัด hop, credential/cookie boundary ข้าม origin และ malformed response
- Cookie jar แยก collection, manual header precedence, literal cookie และ selected cookie snapshots, session-discard, domain/path/secure/expiry/deletion และ redirect/stream cookies จัดการผ่าน Cookie Manager และ template source จับช่วง delete/restore/same-ID recreation และ persistence failure โดยไม่ส่ง cookie ข้าม owner
- รองรับ HTTP/HTTPS/SOCKS proxy ตรงตาม request/global policy และ proxy auth Basic/Digest/NTLM/negotiated ตามชนิด แยก CONNECT/proxy credentials จาก origin และรองรับ routing host override ตาม transport
- Windows trusted roots, per-request/global validation, custom CA, PEM/key และ PKCS#12 client identity ตาม host/port, TLS version bounds และ revocation ตรวจ positive mTLS และ host mismatch, untrusted/expired cert, invalid key, cancellation ตอนเลือก/อ่านไฟล์ รวม HTTP/GraphQL/stream/gRPC ตามความสามารถของ protocol

## 06 · Request authentication

- รองรับ None, Basic, Bearer, API key ใน query/header, Digest, OAuth1, OAuth2, AWS IAM SigV4, Hawk, ASAP, NTLM และ netrc ตาม serializer และ signing semantics เดิม ให้ manual Authorization มี precedence และแยก secret population จาก wire/log ทดสอบ encoding, empty/missing credentials, challenge/retry, redirect, token expiry และ provider/signing error
- Digest รองรับ nonce/stale/qop/charset และตรวจ Authentication-Info proof; OAuth1 signing รวม NO_PREFIX และ parameter order; AWS ตรวจ canonical URI/query, token, body hash และ scoped headers; Hawk ตรวจ payload/ext; ASAP รองรับ key/algorithm ที่เดิมใช้รวม ES512; NTLM รักษา connection handshake; netrc เลือก machine/default จากไฟล์ที่อนุญาต
- OAuth2 ครอบคลุม client credentials, password, authorization code/PKCE, implicit, token exchange และ refresh ตามข้อมูลเดิม รูปแบบ front-channel ใช้ browser/login flow บน Windows รองรับ redirect/callback, state/PKCE, consent, Cancel, timeout, refresh concurrency และ token cache แยก owner ทดสอบเปิด UI แล้วปิด/ลบ/เปลี่ยน owner ระหว่าง login ทั้ง success/refusal โดยไม่เปิดเผย token ผิด origin

## 07 · Environment และ built-in templates

- รองรับ global/collection/folder/selected sub-environment และ private overrides ตาม precedence เดิม เก็บ selection แยก collection, recursive value rendering, variable origin UI, completion ด้วย dot/bracket, escaped keys, array indices และ JSON-string interpolation ที่ escape ถูกต้องแม้ render รอบสอง ตรวจ stale completion, malformed delimiters และ environment ที่ถูกลบ
- Render snapshot ก่อนส่งทุก transport รวม auth, selectors, fields และ body ใช้ Nunjucks-compatible syntax, tag picker/argument editor, file/OS/date/UUID/hash/base64/cookie/prompt และ response-dependent tags พร้อม filter ตามสัญญาเดิม รองรับ dependents ข้าม collection/environment, OAuth และ stream completion; detect cycles, limit recursion, snapshot selections และไม่ใช้ผลเก่าเมื่อ Cancel
- ใช้ Rust native กับ built-in ที่ทำได้ รักษา template compatibility, permission และ upper bounds งานที่ยังต้องใช้ JavaScript ให้ส่งผ่าน Runner ที่ใช้ Grafana k6 2.4.0 ใน Windows AppContainer ทดสอบ file/OS authorization, owner-scoped capabilities, CPU/time/memory/output limits, event drain และ worker exit ข้อกำหนด runtime สำหรับ Runner อยู่ในข้อ 12

## 08 · GraphQL

- Query/variables/operationName ผ่าน HTTP ที่เตรียมด้วย environment/auth เดียวกัน เก็บ schema จาก introspection/cache, completion, operation picker, schema docs, Ctrl-click referenced types และ keyboard navigation รักษา editor focus, caret และ pane sizing
- ทดสอบ grammar/invalid variables, auth/TLS, introspection fail/cancel, refresh และ schema/endpoint/environment ที่เปลี่ยนระหว่าง worker คิวงานต้องตรวจ owner และ cache identity ก่อนส่งผล ผลล้าสมัยหลัง close/reopen ต้องถูกทิ้ง

## 09 · WebSocket และ SSE

- WebSocket เชื่อม ws/wss และจัดการ text/JSON/binary, Ping/Pong/Close, compression threshold, fragmentation และ send queue รักษา order และ ACK/backpressure แยก timeout ที่เข้าคิวจาก timeout ที่กำลังส่ง เก็บ saved payloads พร้อม Duplicate/export/import และ session history; Cancel/deletion/disconnect ต้อง retire source, ไม่มี replay ตอนเปิดใหม่
- SSE รองรับ event/id/retry/comments, UTF-8 และ CR/LF/CRLF ที่คาบ chunk/เดียวก่อน EOF รักษา accepted prefix, event order, redirect/auth/cookie context และจบ dependency ที่ต้องรอ response อย่างถูกต้อง ตรวจ EOF, error, cancel, timeout และ oversize
- ทั้งสองแบบรองรับ filtering/follow/export และ bounded retention ที่นับ bytes จริง รวมไฟล์เก่า compressed SSE histories เก็บ payload เต็มเพื่อ export/Copy/Save ตามขอบเขต storage; ทดสอบ slow consumer, oversized message, reconnect, close/suspend และ ownership หลังสลับมุมมอง

## 10 · gRPC schema, calls และ service config

- รองรับ proto tree/include directory, import/replace/delete แบบ review, common definitions และ reflection v1/v1alpha พร้อม transitive discovery/source scopes การเปลี่ยนลำดับ directory หรือ source/environment ต้องทำ validation ใหม่ คง methods แม้สร้าง example ไม่สำเร็จ ตรวจ bounds 256 source files, 2 MiB/file, 8 MiB source/descriptors, 4096 methods/queries และ 1024 reflection services/files
- gRPC native Rust รองรับ unary, server/client/bidi streaming, explicit Commit/EOF, initial metadata/trailers, binary/duplicate metadata, history/sent messages, templates, Copy/Save เต็มและ preview จำกัด รองรับ Legacy (protobuf.js/Long) และ ProtoJSON โดยการสลับ mode คง saved bodies ตรวจ saved proto เทียบ reflected schema สำหรับ Long, numeric coercion, bytes/Base64, maps/defaults, Any/WKT, oneof, extensions, unknown/required fields และตัวอย่าง
- ตรวจ readiness หลัง peer SETTINGS, metadata limit 128 rows/256 KiB, deadline แยกจาก schema timeout, ACK 30 วินาทีและ bounded delivery, message 20 MiB/ลึก 64, gzip/deflate/multiple members, raw flags, malformed/overflow, status URI/Number/details, trailers-only, missing-status HTTP fallback, EOF และ reset/drop ทดสอบ held ACK, queued send, Cancel, active delete, schema change, close/reopen ทุกทรง RPC
- รองรับ DNS/TXT selection, target canonicalization, proxy/TLS, endpoint subchannel cache, pick_first/round_robin/weighted RR, nested outlier policies, ORCA ต่อ request และ OOB, retry/hedging/throttle/pushback/wait-for-ready และ replay budget ทดสอบ DNS/member changes, READY loss, initial connect failure, held resolver, freshness/deadline, ejection/re-admission, malformed policy/ORCA, ownership และการคืน connection หลัง Cancel

## 11 · Import, export และ API Design

- Review ก่อน additive apply สำหรับ HAR, Postman collections/environments, OpenAPI/Swagger, selected WSDL/XSD และ Hoppscotch รักษา request bytes/order, IDs/remap, environment privacy, auth, body, files, cookie options และ histories ตาม format ใช้ explicit selected assets/external references เท่านั้น Malformed/unsupported input ต้องไม่แก้ workspace เดิมและ imported scripts/hooks คง inert จนสั่งรันอย่างชัดเจน
- cURL import จาก text/clipboard/selected config รักษา POSIX/PowerShell quoting, ANSI-C UTF-8, URL glob and dot segments, method toggles, headers/body/files/stdin, multipart attributes/part headers/encoders, cookie files/literal/discard-session และ request-local network/TLS/proxy/auth/timeouts/redirects/retry/range/limits/host/IP/HTTP version flags Reject unsupported or invalid options และห้ามแก้ request เดิมเมื่อ parse ล้มเหลว Generate Code เฉพาะ cURL Linux shell และ Windows PowerShell ตรวจเอาต์พุตทั้งสองแบบบน Windows ด้วย fixture และ byte-level echo
- เปิด/แก้/จัด format/lint OpenAPI JSON/YAML และสร้าง request samples จาก Swagger 2/OpenAPI 3.x มี diagnostics, rulesets และ safe selected references รองรับ dialect, schema composition/discriminator/examples, path/ref siblings, external JSON byte validation, cycles และ size/cardinality limits ครอบคลุม servers/auth/params/style/explode, JSON suffixes, multipart และ request generation รวม OpenAPI 3.2 QUERY และ custom operations ทดสอบ mixed query order, invalid refs, cancellation และ stale lint/import callbacks
- WSDL SOAP 1.1/1.2 document/literal และ RPC/encoded ที่รองรับ รวม include/redefine, scalar/struct/rectangular/nested arrays, XSD sequence/choice/all/groups/repetition และ bounds ตรวจ unsupported encoding/cycle ก่อน wire แล้ว Send → portable export → additive reimport → reopen → explicit Send ต้องได้ XML และ bytes ตามคาด

## 12 · Collection Runner และ isolation

- เลือก request/suite, order/iterations, test scripts/assertions และแสดงผลราย run พร้อม history ใช้ request engine/auth/environment เดียวกับ interactive Send รองรับ built-in sendRequest callbacks, timers, assertions, env overlay, failure/Cancel และ cleanup
- ใช้ Grafana k6 2.4.0 ที่มากับแพ็กเกจ Windows สำหรับ Runner ทั้งสองโหมด รัน JS สำหรับ assertions และ scripts ใน Windows AppContainer ที่ไม่มีสิทธิ์เข้าถึงเครือข่ายโดยอนุญาตเฉพาะ capabilities ของ built-in ผ่าน host-mediated interfaces จำกัดจำนวน active sessions ไม่เกิน 4 และ runtime memory 128 MiB ตาม metric ของ worker isolation, terminal cleanup 5 วินาที ทดสอบ CPU loop, pending timer/file/network callback, cancellation, detached cleanup, process exit และไม่มีสิทธิ์หลัง owner retired หัวข้อนี้ครอบคลุม runtime parity สำหรับ templates และ Runner
- ทดสอบ explicit execution ของ imported test, run ซ้อน/duplicate click, close/reopen ขณะ sendRequest ค้าง, exact restore และไม่มี replay อัตโนมัติ ขอบเขต runtime คือ built-in features

## 13 · Workspace Git

- ใช้ Git repository เดียวที่ราก workspace และจำ workspace ที่เปิดล่าสุด รองรับ Open และ Clone ทั้ง workspace เมื่อ Connect workspace ไปยังโฟลเดอร์ว่าง ให้คัดลอกเฉพาะข้อมูล YAML ที่เผยแพร่ได้ของทุก collection และเก็บไฟล์ต้นฉบับไว้ ใช้ Commit & Push ครั้งเดียวกับการเปลี่ยนแปลงทุก collection รองรับ status/diff, commit เลือกไฟล์, branches/checkout, Fetch, Pull, Push, merge/conflict review, credentials และ Cancel ใช้ remote ที่ผู้ใช้เลือก
- Drain workspace/cookie/file writers ก่อน transition, ตรวจ working changes และ exact-base, เขียน journal เมื่อ data/ref เปลี่ยนจริงและให้ recovery หลัง restart; validate backup/target identity ก่อน apply ทดสอบ dirty workspace, cancel ก่อน/หลัง mutation, stale dialog, partial failure, conflict และ recovery แบบไม่ทับข้อมูลหรือ commit Secret/private values

## 14 · Windows integration และการตรวจรับ release

- Native menu/accelerators, dialogs, drag/drop, clipboard, file Open/Save, external URLs, About/license, window geometry/zoom/state และ recovery บน multiple monitors/DPI ตรวจ dialog Cancel/held reply, invalid path/scheme, clipboard failure, minimized/offscreen geometry และปิดผ่าน Windows ระหว่างงานด้วยโปรไฟล์แยก
- สร้าง Windows release executable/portable ด้วย Cargo และ Windows CI ตรวจ clean/pinned dependency restore, offline/idempotent vendor preparation, checksum tampering refusal และ source provenance ของ patches รวบรวม dependency/runtime/resource notices ที่ตรงกับ executable และ source obligations จาก bytes จริง
- ใช้ deterministic local peers และ fixtures ที่ตรวจทั้ง wire, behavior/UI, persistence/reopen และ isolation รัน scenarios ที่บันทึกไว้แบบแยก profile/port/process และตรวจว่าปิด/คืนทรัพยากรครบ ใช้ Windows native UI automation สำหรับ GPUI ตรวจ visible startup, keyboard, theme, resize และ accessibility ตาม workflow จริง
- ปิดงานเมื่อ feature acceptance และ migration parity ผ่านกับ source/build เดียวกันหรือเจ้าของปรับ scope โดยตรง ระบุ platform, workflow, fixture, ขอบเขตผลและ cleanup ของหลักฐานที่ใช้ตรวจรับ
