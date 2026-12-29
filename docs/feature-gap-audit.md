# Feature Gap Audit สำหรับ Windows

เทียบ [เกณฑ์ต้นฉบับ](0-index.md) ทั้ง 47 ข้อกับเส้นทางใช้งานและการทดสอบบน Windows แต่ละแถวอ้างอิงบรรทัดของข้อกำหนดโดยตรง ใช้ไฟล์ใน [native](../native/) และ [ชุดทดสอบ](../native/workflows/) เป็นหลักฐาน รายละเอียดการตรวจซอร์สรอบก่อนอยู่ใน [acceptance-audit.md](acceptance-audit.md)

## ผลตรวจ

**ผลทดสอบแอปบน Windows รวม 106 เคส**

- ชุดทดสอบ Rust ผ่าน 85 จาก 85 เคส รวม [Git workflow](../native/workflows/git.rs) ที่ใช้ remote ในเครื่อง ตรวจการรวมไฟล์ การจัดการ conflict และการรับส่งข้อมูลระหว่าง repository รวมถึงการลอง Sync ซ้ำหลัง fetch ล้มเหลวโดยไม่สร้าง commit ซ้ำ

- [Windows UI Automation](../tests/windows.rs) ผ่าน 21 จาก 21 เคส รวมถึงการเชื่อมสอง Collection ไปยัง Workspace เดียวโดยเก็บต้นฉบับไว้ การสลับ Collection ระหว่างเขียนข้อความ commit และการตรวจด้วย `git diff-tree` ว่า commit เดียวมีเฉพาะ `Alpha/request-0.yaml` และ `Beta/request-1.yaml` หลังเปิดแอปใหม่และหลัง Clone ยังพบทั้งสอง Collection บน branch เดิม รวมถึงทดสอบสร้าง Workspace ด้วยชื่ออย่างเดียวหรือเลือก Git ใน Advanced options ตัดการเชื่อมต่อ เปิดใหม่ และเชื่อมกลับ

**ผลตรวจย้อนหลังของรอบ Collection ก่อนย้าย Git ไปที่ราก workspace**

- [Windows UI Automation](../tests/windows.rs) เปิดเมนูแยกตาม Collection ผ่านชื่อปุ่มในระบบช่วยการเข้าถึง รวมถึงตัวเลือกบัญชี GitLab การทดสอบนี้ไม่ได้เปรียบเทียบภาพตอนเลื่อนเมาส์
- [บัญชี Git](../native/workflows/git.rs) ใช้ repository จำลองสองชุด ตรวจด้วย Git ว่าการ Clone จำชื่อบัญชีคนละชื่อสำหรับโฮสต์เดียวกันได้ แยกจากการทดสอบ [ค้นหา repository](../native/git_repos.rs) ด้วยข้อมูล GitHub และ GitLab จำลอง ยังไม่ได้เข้าสู่ระบบด้วยบัญชีจริง
- [API Diff](../native/api_diff.rs) ตรวจการรวมค่าจากคนละส่วน ลำดับของแถวชื่อซ้ำ การรักษาเนื้อหา JSON และการแสดง YAML กรณีลบไฟล์
- [YAML](../native/collection.rs) อ่านเฉพาะไฟล์ Request ที่รู้จักเมื่อแก้ข้อมูล ตรวจโครงสร้างใหม่เมื่อมีการย้าย เพิ่ม หรือลบไฟล์ และรักษาข้อมูลที่อ่านได้ครั้งล่าสุดเมื่อ YAML เสีย
- [History](../native/workflows/storage.rs) บันทึก 57 รายการ ตรวจว่าหลังบันทึกและเปิดใหม่มีข้อมูลเต็มในหน่วยความจำ 25 รายการ ตรวจการอ่านข้อมูลเก่าเมื่อเพิ่มและลบแถวแล้วบันทึกซ้ำ ข้อนี้ตรวจจำนวนรายการที่โหลด ยังไม่ได้วัด Working Set รอบใหม่

รอบ YAML และ Source Control รุ่นก่อนใช้ Git ที่ราก workspace ผ่านการทดสอบแอป 84 เคสและ GPUI บน desktop แยก 18 เคส การทดสอบ vendor แยกจากชุดนี้ ตัวเลขประสิทธิภาพด้านล่างเป็นผลก่อนเปลี่ยนระบบจัดเก็บ ดู [วิธีรันซ้ำ](../README.md#workflow-tests-on-windows) ใช้โปรไฟล์และ Git repository ชั่วคราว ปิด socket และ process ของ fixture หลังใช้งาน ไม่ใช้บัญชีหรือ remote ของโครงการ

**ประสิทธิภาพบน Windows** วัด Release เดิมและ [Release ที่ปรับ GPUI](../README.md#build-offline-from-verified-vendor-sources) ต่อกันบนเครื่องเดียวกันที่ 96 DPI ใช้ desktop แยก อุ่นเครื่องรุ่นละ 1 request แล้ววัดค่ากลางจาก 3 โปรไฟล์ใหม่ต่อรุ่น แต่ละโปรไฟล์มี 1,000 requests ใน 101 โฟลเดอร์ ตรวจหน้าต่างทุก 8 ms เท่ากัน ใช้ UI Automation สลับ 13 แท็บ รอพบช่องของแต่ละแท็บ วัดหน่วยความจำทันทีที่กลับถึง Body แล้วสั่ง Save ทางเมนู ตรวจจำนวน request และเทียบเนื้อหา backup กับต้นฉบับ

| ค่าที่วัด | ก่อน | หลัง | เป้าหมาย |
|---|---:|---:|---:|
| เริ่ม process จนพบช่อง Body | 538 ms | 327 ms | < 400 ms |
| สลับ 13 แท็บรวมการค้นหา control | 477 ms | 177 ms | < 250 ms |
| เวลา CPU ของ process ช่วงสลับแท็บ | 391 ms | 203 ms | — |
| Working Set หลังสลับแท็บ | 110.1 MiB | 89.8 MiB | < 80 MiB |
| Peak Working Set ถึงจุดวัด | 112.4 MiB | 89.8 MiB | — |
| Private bytes หลังสลับแท็บ | 160.6 MiB | 139.9 MiB | — |
| สั่ง Save จนพบ Saved locally | 55 ms | 38 ms | < 30 ms |

ค่ากลางผ่าน 2 จาก 4 เป้า เวลาเปิดรุ่นใหม่อยู่ที่ 320–426 ms จึงยังมีรอบที่เกิน 400 ms เวลารวม UI Automation ไม่ใช่เวลาแฝงต่อคลิก รอบวินิจฉัยแยกพบว่าแค่เปิด 1 request แล้วสลับแท็บก็ใช้ Working Set 86.2 MiB และการบันทึก 1,000 requests จนพบ backup และไฟล์ pending หายไปใช้ค่ากลาง 33 ms ยังคงตรวจไฟล์และ sync ก่อนยืนยันการบันทึก

[Sidebar](../native/sidebar.rs) เก็บผลเรียงและค้นหา ใช้ uniform_list กับ cached view สร้างเฉพาะแถวในจอ และนำโหนด [Accessibility](../native/accessibility.rs) เดิมกลับมาใช้ [Client](../native/main.rs) สร้างช่องกรอกบางส่วนเมื่อเปิดแท็บ ใช้ Arc ร่วมกับ History และสร้าง preview เมื่อแสดงผล การเปิดโปรไฟล์ยังอ่านและตรวจ History ทั้งหมด [Workspace](../native/model.rs) เขียน JSON แบบกระชับ และใช้ผลตรวจเดิมเมื่อ identity และไบต์ตรงกัน [เครื่องมือ Release](../tools/src/release.rs) ใช้อุปกรณ์ Direct3D ที่ผ่านการตรวจแล้วซ้ำในสำเนาชั่วคราวของ GPUI 0.2.2 ต้องทบทวนส่วนนี้เมื่อเปลี่ยนรุ่น GPUI

ตรวจผ่าน 80 เคสแอป, 15 เคส GPUI บน Release ที่ใช้วัด และ 1 เคสเครื่องมือ vendor รวมทั้งตรวจ dependency 895 รายการก่อน build

- **สิ่งที่แก้** เพิ่ม Cancel เมื่อขอสิทธิ์อ่าน OS และ cookie, แก้ตำแหน่งหน้าต่างเมื่อปัดเศษ DPI, ให้ Proxy Digest ส่งซ้ำหลังรับ challenge ครบแม้ปิด connection, ป้องกัน WinHTTP ข้ามพร็อกซีไปยัง loopback และจำกัดหน่วยความจำ Runner ทั้งระดับ process และ job
- **ระบบจำลอง** ใช้ TLS peer และ CA ชั่วคราวสำหรับ OAuth และ Git HTTPS, สร้าง HTTP/2, WebSocket, SSE และ gRPC peer ในเครื่อง จำลอง DNS ด้วยรายชื่อ endpoint, จำลอง disk full ที่ตัวเขียนไฟล์, ใช้ Windows file sharing ขัดจังหวะ journal และเรียก OLE ด้วย Shell data object จริง
- **ขอบเขต build** ตรวจ vendor 895 crates และ build release จาก CARGO_HOME ใหม่แบบ offline โดยใช้ target เดิม ชุดทดสอบแอปใช้ test profile ส่วนผล UIA เสริมเรื่อง layout, keyboard และการปิดระหว่าง OAuth/Runner มาจากการตรวจแยกก่อนหน้านี้
- **ยังไม่ยืนยันครบ** ข้อที่มีหลักฐานเพียงบางเส้นทางระบุส่วนที่เหลือในคอลัมน์สุดท้าย ยังสรุปไม่ได้ว่าทุกเงื่อนไขผ่านหรือแอปมี feature parity ครบ
- **พักตามคำสั่ง** งานตรวจ ZIP และ checksum ของแพ็กเกจ การรับรองโดยผู้ใช้บน Windows และการตรวจ notices ของ dependency สี่รายการ

**วิธีอ่าน** ช่องหลักฐานสรุปกรณีที่ตรวจแล้ว ช่องสุดท้ายคือกรณีที่ยังไม่ได้พิสูจน์แบบครบวงจร การมีโค้ดหรือผ่านตัวอย่างหนึ่งกรณีไม่ได้ยืนยันทุกเงื่อนไขในแถวนั้น

| เกณฑ์ | เส้นทางในซอร์ส | สิ่งที่ตรวจได้ | ขอบเขตที่ยังไม่ยืนยัน |
|---|---|---|---|
| [01.1](0-index.md#L7) | main.rs · main, Client::start, finish_job | ระหว่าง HTTP ค้าง UI ยังยกเลิกได้ ตรวจ timeout, socket และ history รวมการหยุด Runner, gRPC หลัง DATA และ dialog ระหว่างปิด | worker ทุกประเภทภายใต้โหลดพร้อมกัน |
| [01.2](0-index.md#L8) | Cargo.toml, tools, sandbox.rs | Cargo release แบบ locked/offline ใช้ CARGO_HOME ใหม่กับ vendor ที่ตรวจแล้ว ไม่ต้องใช้ JS ใน build | clean CI ที่ไม่มี build artifacts เดิม |
| [01.3](0-index.md#L9) | main.rs · on_window_should_close, accessibility.rs | ตรวจโปรไฟล์ว่าง/มีข้อมูลและสถานะผ่าน UIA เมื่อ primary หาย ปฏิเสธ Save และคง backup เมื่อปิด | การเริ่ม GPUI เมื่อ driver หรือทรัพยากร desktop ล้มเหลว |
| [01.4](0-index.md#L10) | main.rs, git_ops.rs | ใช้งานออฟไลน์โดยไม่ลงชื่อเข้าใช้ ตรวจไม่มี replay เมื่อเปิดใหม่และไม่เรียก origin โดยตรงใน proxy fixture | จับ traffic ทั้ง process ตลอดอายุแอป |
| [02.1](0-index.md#L14) | collection.rs · open_index, library.rs · open_collections | เปิดจากแอปเปล่า บันทึกสคริปต์แยกตาม request เปิดซ้ำ ตรวจการแก้จากภายนอก ปฏิเสธ YAML เสียและให้ยืนยันก่อนทิ้ง draft | การย้ายข้ามดิสก์ที่ถูกตัดไฟระหว่างเขียน |
| [02.2](0-index.md#L15) | model.rs · save, restore_backup, repair_primary | จำลอง ERROR_DISK_FULL หลัง 32 ไบต์ ตรวจ cookie ที่บันทึกและยังค้าง ล็อกไฟล์ระหว่างหมุน backup และลบ journal ให้ process ใหม่กู้ข้อมูลตรงไบต์ | ตัดไฟจริงและไฟล์ระบบอื่น |
| [02.3](0-index.md#L16) | main.rs · finish_job, open | ปิดระหว่าง HTTP, OAuth, Runner และ Attach ตรวจ history อ้าง ID ที่สร้างใหม่ไม่ได้และไม่ replay | สร้าง ID เดิมซ้ำระหว่าง callback ทุกชนิด |
| [02.4](0-index.md#L17) | collection.rs · export_requests, git.rs · validate_public_request, vault.rs | ปฏิเสธ credential ใน header และ binary JSON ตัด Auth และ private environment/history ตรวจ OAuth และ signing ไม่รั่วใน fixture | ข้อมูลลับที่ฝังในข้อความอิสระหรือ log นอกแอป |
| [03.1](0-index.md#L21) | main.rs · render, accessibility.rs | Windows UIA เปิด 13 panel ตรวจโฟกัสช่องแก้ไข เมนู Enter/Space/Tab/Esc และสถานะ AccessKit | การอ่านออกเสียงของโปรแกรมอ่านหน้าจอแต่ละตัว |
| [03.2](0-index.md#L22) | groups.rs · group, shift_group, main.rs · act | ค้นหาใน 1,000 requests ข้ามสอง collection ที่มีชื่อคล้ายกัน สลับ All/Current ตรวจ Pin ถูก ID หลังเปิดใหม่ รวมย้าย/คัดลอก/ยกเลิกลบ | ทุกลำดับของการแก้ไขระหว่างค้นหา |
| [03.3](0-index.md#L23) | main.rs · saved_bounds, display_placement.rs | หน้าต่าง 1440/900/760 ที่ 96 DPI และจอจำลองฝั่งซ้ายที่ 96/120/144/168/192 DPI ตรวจพิกัดและตำแหน่งนอกจอ | การย้ายจอกายภาพระหว่างรัน |
| [04.1](0-index.md#L27) | http.rs · request_url, ordered_rows.rs | GPUI แก้ bulk และเพิ่ม row แล้วส่ง query ซ้ำตามลำดับกับ header จาก OS info ไปยัง peer จำลอง ตรวจ Extract, toggle, Host และ QUERY แยกกัน | การจัดรูปแบบจากการพิมพ์และ paste ทุกรูปแบบ |
| [04.2](0-index.md#L28) | http.rs · send_with_client, multipart_body | ส่ง snapshot หลังไฟล์หาย ตรวจ Unicode/Base64/multipart เปิด Attach จริง ยืนยันสลับ panel ไม่ได้ ปิดขณะค้างแล้ว dismiss ไม่เปลี่ยนโปรไฟล์ | owner ถูกแทนที่ระหว่าง picker ทุกชนิด |
| [04.3](0-index.md#L29) | model.rs · record_at, latest_response | Send แล้วสลับแท็บยังผูก owner เดิม แก้ URL แล้วเก็บ detached เท่านั้น timeout ไม่เก็บข้อมูลบางส่วน ตรวจ Cancel ระหว่าง gRPC และ SSE | สลับหลาย owner พร้อม Cancel ทุกโปรโตคอล |
| [04.4](0-index.md#L30) | response.rs · preview, save, pdf.rs | HTML inert, XPath, charset, PDF เป็น PNG และยกเลิก WinRT ตรวจ Copy เมื่อ clipboard ถูกล็อกพร้อมข้อความไทยเกิน preview และบันทึกครบ | media ทุก codec และทุกขนาด |
| [05.1](0-index.md#L34) | http.rs · network_builder | 307 → 303, retry, gzip, connect_to และ ALPN HTTP/1.1 กับ HTTP/2 ผ่าน TLS peer ตรวจ HTTP/2 preface, headers และ DATA | routing หลายชั้นทุกแบบ |
| [05.2](0-index.md#L35) | cookies.rs · jar, snapshot, restore | manual precedence, collection isolation, SSE redirect, jar ผิดรูปและดิสก์เต็ม ตรวจ live jar, retry, เปิดใหม่และกู้ backup | การแก้ cookie ระหว่าง stream พร้อมกันทุกชนิด |
| [05.3](0-index.md#L36) | http_proxy.rs, proxy_digest.rs, winhttp.rs | Basic และ Digest 407 ทั้งปิด/คง connection, SOCKS5 และ SOCKS5h, NTLM/Negotiate ผ่าน WinHTTP ตรวจ CONNECT ไม่มี credential และไม่ส่งซ้ำเมื่อ challenge ผิดหรือปิด ตรวจปฏิเสธ loopback ที่อาจข้าม proxy | ยืนยันตัวตนสำเร็จด้วย Windows domain |
| [05.4](0-index.md#L37) | tls.rs · for_endpoint, identity.rs | ตรวจ CA, hostname, PEM, PKCS#12, รหัสผ่านผิด, CRL และใบหมดอายุปี 2000 ยืนยัน TLS alert ก่อนส่ง HTTP | TLS failure บนทุก transport |
| [06.1](0-index.md#L41) | signing.rs · apply, render.rs | manual precedence, Basic/Bearer, API key, netrc, OAuth, AWS, Hawk เทียบ MAC คงที่ และ ASAP ตรวจ ES512 ด้วยกุญแจชั่วคราว | เทียบ serializer กับโปรแกรมเดิมทุก scheme |
| [06.2](0-index.md#L42) | digest.rs · verify, signing.rs | ตรวจ Digest proof ใน trailers ทั้ง MD5/SHA-256/SHA-512-256 และ proof ผิด, stale nonce, multipart, OAuth1 NO_PREFIX, S3 และ WinHTTP ปฏิเสธ challenge ผิด | Windows handshake จนสำเร็จกับ domain และ algorithm ทุก variant |
| [06.3](0-index.md#L43) | auth.rs · exchange_with_client, browser_auth.rs, model.rs | callback ผิด state, code, denial และปิดขณะรอ TLS ใช้ HTTPS provider จำลองตรวจ PKCE, refresh rotation, invalid_grant และเพดาน 64 KiB | ลบ owner ระหว่าง browser login และหน้าจอยินยอมภายนอก |
| [07.1](0-index.md#L47) | render.rs · variables, binding_path | ทดสอบ precedence เมื่อลบ environment, recursive interpolation, GraphQL escape, ปฏิเสธ picker เก่าหลังเปลี่ยนแท็บหรือเพิ่ม private key ชื่อเดียวกัน | แก้ต้นทางพร้อมหลาย editor |
| [07.2](0-index.md#L48) | render.rs · response, templates.rs | typed locals, ancestor 512 ระดับ, อ้าง history ข้าม collection และ environment ปฏิเสธ detached หลังสร้าง ID เดิมและห้ามใช้ token นอก Auth | stream tags ทุกชนิดระหว่าง reconnect |
| [07.3](0-index.md#L49) | main.rs · bind_input, render.rs · Inputs | UIA ยกเลิกและยืนยัน OS info ใหม่แล้วส่ง platform ไปยัง peer โดยไม่บันทึกค่า ตรวจสิทธิ์ file/OS และขอบเขต 32 รายการ/8 MiB รวมเกินหนึ่งไบต์ | snapshot ทุกชนิดขณะย้าย owner |
| [08.1](0-index.md#L53) | graphql.rs · referenced_type, main.rs · schema_key | introspection, completion, lint, operation, nested list/union, inline และ named fragment พร้อม tab/CRLF และตรวจโฟกัสบน UI | การย้าย caret ทุก pane ด้วยเมาส์ |
| [08.2](0-index.md#L54) | main.rs · schema_key, graphql.rs | ระหว่างถือ introspection ตรวจว่า Auth/Network/Environment/Signing เปลี่ยนผ่านแท็บไม่ได้ แก้ URL แล้วไม่บันทึก schema เก่าหรือเขียนทับ query ตรวจ strict/raw และ Cancel | การเปลี่ยนข้อมูลภายนอกระหว่าง callback ทุกจังหวะ |
| [09.1](0-index.md#L58) | stream.rs · websocket | ตรวจ ACK หลัง flush, queue เต็ม, Cancel ค้าง และจำลอง peer หยุดระหว่าง handshake จนข้อความหมดอายุ ตรวจปลายทางได้เฉพาะ Close ใหม่ | หยุดและปลุกระบบปฏิบัติการจริง |
| [09.2](0-index.md#L59) | stream.rs · read_sse, dispatch_line | data พอดี 2 MiB, BOM, reconnect, 204 และ Cancel กลาง event ตรวจ redirect ภายใน origin คง auth/cookie และข้าม origin ไม่ติดต่อ peer ที่สอง | redirect ร่วมกับ proxy และ TLS ทุกแบบ |
| [09.3](0-index.md#L60) | stream.rs · Transcript, filter_transcript | filter คง transcript เต็ม ตรวจ event ก่อน error และเลิกแสดง live preview เมื่อแก้ URL แล้ว peer ปิด | follow และ export ข้าม OS suspend และ legacy history ทุกรุ่น |
| [10.1](0-index.md#L64) | protos.rs · review_edit, reflection.rs · discover | ตรวจ include tree เมื่อสลับและลบ dependency เรียก reflection แบบ v1alpha fallback รับ service และ dependency ต่อกันสองระดับผ่าน stream แยก | schema ใหญ่ ชนเพดาน และ dependency cycle ทุกชนิด |
| [10.2](0-index.md#L65) | grpc.rs · send, interactive | RPC 4 แบบ, metadata, trailers, Commit และ EOF เทียบไบต์ ProtoJSON/Legacy สำหรับ fixed64 สูงสุด, binary, Timestamp, map และ Long จาก reflection | extensions และ well-known types ทุกตัว |
| [10.3](0-index.md#L66) | grpc.rs · CheckedChannel, GzipFrames | gzip หลาย member ข้าม DATA, malformed, ขนาดและ deflate สองทิศทาง ยกเลิกหลัง DATA ขณะรอ trailers ตรวจ peer คืน body และ Commit ไม่ซ้ำ | reset และ deadline ระหว่างทุก frame |
| [10.4](0-index.md#L67) | grpc_policy.rs, grpc_transport.rs | จำลอง DNS เปลี่ยนสมาชิก, SETTINGS/GOAWAY และ READY loss, reuse, retry, hedge แล้ว Cancel งานแรก ตรวจ ORCA 3:1, ซ้ำ, blackout, หมดอายุ และพัก/คืน endpoint | resolver จริงค้างร่วมกับการเปลี่ยนนโยบายทุกจังหวะ |
| [11.1](0-index.md#L71) | transfer.rs · import, main.rs · act | เปิด collection YAML จากโฟลเดอร์และนำเข้า Hoppscotch, Swagger, Postman และ HAR ตรวจ ID, query ซ้ำ, inherited auth, binary history, ไม่รัน script และ remap | asset, auth และ history ทุกชุดผสมข้าม format |
| [11.2](0-index.md#L72) | transfer.rs · curl, curl.rs | Git Bash และ PowerShell 7 ส่ง 6 ครั้ง ตรวจ config -K, binary NUL/CRLF/non-UTF8, ไฟล์หาย, HTTP/1.1, noproxy, connect/max timeout, size และไม่ตาม redirect | flag และ multipart encoder ทุกชุดผสม |
| [11.3](0-index.md#L73) | references.rs, runner.rs · lint, transfer.rs | Swagger 2 YAML พร้อม local ref และ query หลายค่า, OpenAPI 3.2 QUERY ผ่าน format/lint/import/cURL/send และ selected external JSON ผิดรูป | dialect อื่นและ callback เก่าระหว่างแก้ไข lint/import ใน UI |
| [11.4](0-index.md#L74) | wsdl.rs · bundle, transfer.rs | SOAP 1.1 ผ่าน XSD ส่ง, export, import, save, reopen และส่งซ้ำตรงไบต์ ตรวจ SOAP 1.2 RPC encoded และ nested rectangular arrays รวม encoding ผิด | การรวม redefine, groups และ choice ทุกแบบ |
| [12.1](0-index.md#L78) | runner.rs · run_suite | ลำดับ suite, assertions, budget 1,000 ขั้น/10 callbacks, manual header ชนะ Bearer, token ไม่อยู่ในรายงาน ตรวจ timer และ network พร้อมกัน | auth ที่ต้องใช้ระบบ domain |
| [12.2](0-index.md#L79) | sandbox.rs, runner.rs · run_script | ทดสอบชนเพดานจริง Worker ถูกปฏิเสธการจัดสรรและเริ่มใหม่ได้ ตรวจ Job 128 MiB, จำกัด private commit 126 MiB, รับ 4 งาน ปฏิเสธงานที่ 5 และ cleanup ภายใน 5 วินาทีในกรณีที่วัด | pending file และการแยก cleanup เมื่อ OS ค้าง |
| [12.3](0-index.md#L80) | runner.rs, main.rs · finish_job | import Postman test แล้วสั่งรัน script ที่เก็บไว้ ตรวจ assertion และ callback โหลด JSON ใหม่ ID เดิมไม่รันซ้ำ ตรวจปิด GPUI ขณะ sendRequest ค้างแยกกัน | ลำดับทั้งหมดผ่านการคลิก UI ใน process เดียว |
| [13.1](0-index.md#L84) | workspace_git.rs · Binding, git_ops.rs · workspace_status, git_ui.rs · git_refresh, tests/windows.rs | ชุดทดสอบครอบคลุม Connect ไปยังโฟลเดอร์ว่างและตรวจต้นฉบับ, สลับ branch, diff และ commit จากสอง collection ใน repository เดียว, Clone และเปิด workspace ใหม่ ทดสอบ Sync now, Fetch, Merge, Push, Pull และ HTTPS จำลอง Windows UI ตรวจตัวเลือก Sign in, ชื่อ Repository ใน Settings, Sync คลิกเดียวจากแถบหลัก และ Details ที่แสดงเฉพาะส่วนที่เปลี่ยน เปิดทุกส่วนได้ ทดสอบแก้ URL ออฟไลน์แล้ว Sync ซ้ำ เลือกทั้งไฟล์หรือเปิด Advanced options ตรวจว่า remote ยังไม่เปลี่ยนก่อนกด Resolve & sync จากนั้นตรวจ YAML, parent ทั้งสองของ merge และสถานะไฟล์ที่ไม่มีงานค้าง | การเข้าบัญชีจริงกับผู้ให้บริการ Git ภายนอก |
| [13.2](0-index.md#L85) | git_ops.rs · reviewed_diff, run_reviewed, recovery | ตรวจ review เก่า, กู้คืน journal หลัง Fetch ล้มเหลว, recovery ไม่ทับไฟล์อื่น, Cancel ก่อน clone และระหว่าง HTTPS fetch ตรวจ refs, config, journal และ socket | หยุด process จริงระหว่างการเปลี่ยน ref ทุกช่วง |
| [14.1](0-index.md#L89) | window_menu.rs, display_placement.rs, file_drop.rs | เมนู, UIA, Close ระหว่าง dialog, clipboard ถูกล็อก, Shell Unicode ผ่าน IDropTarget ตั้งแต่ DragEnter/Leave จน Drop, queue เต็มและ owner ปิด, จอจำลองหลาย DPI | ลาก pointer กายภาพและย้ายจอจริง |
| [14.2](0-index.md#L90) | .github/workflows/windows.yml, tools/src/verify.rs | release แบบ locked/offline ด้วย CARGO_HOME ว่างและ vendor 895 crates ตรวจ fixture เตรียมซ้ำ ปฏิเสธการแก้ source และ archive | clean CI จาก target ว่างและงาน 1, 3 ที่พักไว้ |
| [14.3](0-index.md#L91) | tests/windows.rs, native/workflows.rs | แยก profile, process, peer, port และ desktop ตรวจ wire, save/reopen, UIA, keyboard, theme, dialog และคืนทรัพยากร | ทุก control กับเครื่องมือช่วยการเข้าถึงภายนอก |
| [14.4](0-index.md#L92) | README.md · Workflow tests | บันทึก platform, วิธีรัน, fixture, cleanup, ผลและข้อจำกัดของระบบจำลอง ใช้โค้ดแอปชุดเดียวกับ release build | ยังไม่รับรอง migration parity ทั้งระบบและงานที่พักไว้ |
