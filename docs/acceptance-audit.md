# ผลตรวจ Insomnium สำหรับ Windows ตามแผน 14 หมวด

**ตรวจซ้ำ 47 เกณฑ์ใน [แผน 14 หมวด](0-index.md)** พบจุดที่ต้องแก้เพิ่มในหมวด 02, 04, 05, 06, 07, 08, 10 และ 11 ส่วนหมวด 01, 03, 09, 12, 13 และ 14 ยังไม่พบข้อผิดพลาดใหม่ที่ยืนยันได้จากการอ่านโค้ด การตรวจรับด้วยการใช้งานจริงยังไม่ครบ

**ข้อจำกัดที่ยังมีผล** — โฟลเดอร์ใหม่มี request แรกและย้ายได้ภายใน collection เดียว WinHTTP CONNECT ใช้ trust ของ Windows การส่งซ้ำแบบ HTTP ใช้กับ Send ปกติที่ไม่มี Signing, proxy challenge หรือ exact header และใช้เวลารวมทุกครั้งภายใน deadline เดียว การนำเข้า `--path-as-is` ปฏิเสธ path ที่ URL parser เปลี่ยน และไม่เปิด `--location-trusted` Git ใช้ HTTPS หรือ local path และจำกัดการแก้ conflict ที่ไฟล์ portable

ตรวจเฉพาะซอร์สและการคอมไพล์ตามขอบเขตที่เจ้าของกำหนด ยังพักการตรวจ ZIP กับ checksum ของแพ็กเกจ การใช้งานผ่านหน้าจอ Windows และการตรวจหรือเติม notices ของ dependency สี่รายการ ผ่าน `cargo +stable fmt --all -- --check`, `git diff --check` และ `cargo +stable build --release --locked --offline` โดยใช้ vendor ในเครื่องและเอา Bun ออกจาก PATH ของกระบวนการ build มีคำเตือน rustls สองตำแหน่งและข้อเตือนความเข้ากันได้ในอนาคตของ proc-macro-error2

## อ่านผลอย่างไร

| สถานะหลักของแต่ละข้อ | จำนวน | ความหมาย |
|---|---:|---|
| พบโค้ด | 19 | ตามเส้นทางการทำงานในซอร์สได้ แต่ยังต้องมีผลการใช้งานตามกรณีในแผน |
| ปรับโค้ด | 23 | แก้ในแอปแล้วตามรายการด้านล่าง ยังมีเงื่อนไขเฉพาะเส้นทางและกรณีที่ต้องตรวจรับ |
| ช่องว่างเดิม | 0 | ข้อ 10.3 ที่พบในรอบแรกมีโค้ดแก้แล้ว จัดเป็นพบโค้ดและยังรอผลบน wire |
| รอหลักฐาน | 4 | ข้อกำหนดเน้นผลข้ามขั้นตอนหรือการทำงานจริง หลักฐานที่พบยังตัดสินไม่ได้ |
| พักตรวจ | 1 | ข้อ 14.2 มีส่วนที่เจ้าของให้ข้าม จึงระบุเฉพาะสิ่งที่เห็นจากไฟล์ตั้งค่า |

แต่ละแถวอ้างถึงหนึ่ง bullet ในแผนโดยตรง สถานะไม่ใช่คะแนนหรือจำนวนฟีเจอร์ที่ผ่าน หนึ่งแถวมีหลายเงื่อนไข การพบโค้ดหรือไฟล์สถานการณ์เพียงอย่างเดียวไม่ยืนยันผลบน Windows

## งานที่ควรจัดลำดับก่อน

1. **ยืนยัน gzip หลายสมาชิกใน gRPC (10.3)** — [ตัวอ่านใหม่](../native/grpc.rs#L975) รวมทุกสมาชิกต่อข้อความหลังเจรจา gzip และส่งต่อเฟรมที่คลายแล้วไปยัง tonic ตรวจทั้งขนาดบน wire และขนาดรวมหลังคลาย เกณฑ์ปิดคือได้ bytes ครบทุกสมาชิก ปฏิเสธสมาชิกถัดไปที่เสียและข้อมูลเกินเพดาน รวมกรณีเฟรมถูกแบ่งข้าม HTTP/2 DATA
2. **ยืนยันความเข้ากันได้ของ header และ GraphQL (04.1, 08.2)** — ทวนค่าเริ่มต้นและ direct HTTP/1.1 ที่ใช้ลำดับ exact กับ peer และเทียบ Send กับ Send raw query ในกรณีไวยากรณ์ที่เซิร์ฟเวอร์รองรับแต่ parser ในเครื่องไม่รองรับ
3. **ยืนยันการไม่สูญข้อมูลและการแยกเจ้าของ (02.2–02.4, 04.3, 06.3, 12.2–12.3, 13.2)** — จุดเสี่ยงคือผลเก่ากลับมาหลัง Cancel หรือเปลี่ยน owner, recovery ทับข้อมูล, สิทธิ์ค้างของ worker และข้อมูลส่วนตัวหลุดไปกับ export
4. **ผูกผลตรวจรับกับซอร์สเดียวกัน (14.3–14.4)** — บันทึกเวอร์ชันซอร์สและ build, Windows, workflow, fixture, ผลที่คาดและผลจริง รวมการคืน process, port และ profile ต่อกรณี ก่อนใช้คำว่าผ่าน

## ฐานหลักฐานและข้อจำกัด

- ตรวจ working tree ที่มี HEAD `bb29d6ec` โดยอ่านไฟล์จริง รวมไฟล์ untracked เช่น `native/`, `tools/`, `docs/`, `.github/` และ Cargo manifests การ checkout แค่ HEAD ไม่ได้ให้ซอร์สชุดนี้
- ลายนิ้วมือซอร์สที่ตรวจ 76 ไฟล์เป็น SHA-256 `98C55B714741DB2530A8685D1D09608EC654D6F64E57951CEFDBBA3ECFD9D2A4` ครอบคลุมไฟล์ชั้นแรกใน `native/`, `tools/src/`, `.github/workflows/` และ `Cargo.toml`, `Cargo.lock` ทั้งที่ root และ tools พร้อม `docs/0-index.md`, `README.md`, `CLAUDE.md` เรียง relative path แบบ ordinal ใช้ / คำนวณจากบรรทัด `SHA256  path` ใช้ hash ตัวพิมพ์ใหญ่ เว้นสองช่อง เชื่อมด้วย LF ไม่มี LF ท้าย เข้ารหัส UTF-8 ใช้ระบุซอร์สเท่านั้น
- ใช้ [README](../README.md) เป็นคำอธิบาย workflow และ [CLAUDE.md](../CLAUDE.md#L3) กำหนดขอบเขต Windows กับ built-ins ไม่ได้นับ installer, signing หรือ VM เป็นงานค้าง
- [Windows CI](../.github/workflows/windows.yml#L80) มีคำสั่งตรวจ startup และ UI Automation บางส่วน พบตัวอย่างใน `target/` เช่น `history-cancel-check.js`, `migrate-release-ui.ps1`, `runner-close-ui.ps1`, `ws-wire-acceptance.js` และ `soap-wire-acceptance.js` โฟลเดอร์นี้ [ถูก ignore](../.gitignore#L1) บางตัวสร้างโปรแกรมตรวจแยก ไม่พบรายงานที่จับคู่ผลครบทุกข้อกับซอร์สชุดนี้ จึงไม่ยกผลเก่ามารับรองรุ่นปัจจุบัน

## ผลรายข้อ

เลขด้านซ้ายเปิดบรรทัดข้อกำหนดในแผน ลิงก์ท้ายข้อเปิดซอร์สที่ใช้อ้างอิง

[01](#section-01) · [02](#section-02) · [03](#section-03) · [04](#section-04) · [05](#section-05) · [06](#section-06) · [07](#section-07) · [08](#section-08) · [09](#section-09) · [10](#section-10) · [11](#section-11) · [12](#section-12) · [13](#section-13) · [14](#section-14)

<a id="section-01"></a>

### 01 · โครงแอปและการทำงานบน Windows

**[01.1](0-index.md#L7) · พบโค้ด** — Cargo ระบุไบนารี Windows และ GPUI มี event loop, Client, งานเบื้องหลัง, ตัวจับเวลา, สัญญาณยกเลิกและการจัดเก็บ Workspace แยกโมดูล

- **ต้องตรวจต่อ** — ตรวจการแจ้ง progress, timeout และปิดงานค้างในแต่ละชนิดงาน
- **หลักฐาน** — [Cargo.toml:7](../Cargo.toml#L7) · [Cargo.toml:43](../Cargo.toml#L43) · [main.rs:817](../native/main.rs#L817) · [main.rs:5226](../native/main.rs#L5226) · [model.rs:349](../native/model.rs#L349)

**[01.2](0-index.md#L8) · พบโค้ด** — หน้าจอและ integration ใช้ Rust/GPUI ไม่พบ Tauri, Wry หรือ Tao ใน Cargo.lock เครื่องมือ vendor และ CI ใช้ Cargo ส่วน Bun ตรวจรุ่นใน Runner

- **ต้องตรวจต่อ** — CI ใช้ PowerShell จัด SDK และ staging บางขั้น ตรวจ restore จาก checkout สะอาดก่อนรับรอง lineage
- **หลักฐาน** — [main.rs:43](../native/main.rs#L43) · [tools/src/main.rs:1](../tools/src/main.rs#L1) · [.github/workflows/windows.yml:43](../.github/workflows/windows.yml#L43) · [sandbox.rs:1222](../native/sandbox.rs#L1222) · [runner_script.js:22](../native/runner_script.js#L22)

**[01.3](0-index.md#L9) · พบโค้ด** — อ่านโปรไฟล์ตอนเริ่ม เปิดหน้าต่างพลาดมี Windows error dialog ปิดระหว่างงานจะขอ Cancel และไม่ปิดจนงานจบ ถ้ายังไม่ได้ Save จะขอให้ยืนยันการทิ้งข้อมูล

- **ต้องตรวจต่อ** — ยืนยันโปรไฟล์ว่าง มีข้อมูล เสีย และ resource error รวม Save แล้วปิดขณะงานยังไม่ drain
- **หลักฐาน** — [main.rs:5238](../native/main.rs#L5238) · [main.rs:5316](../native/main.rs#L5316) · [main.rs:5354](../native/main.rs#L5354) · [model.rs:349](../native/model.rs#L349)

**[01.4](0-index.md#L10) · พบโค้ด** — โปรไฟล์อยู่ในเครื่อง การเชื่อมต่อใช้ endpoint หรือ Git remote ที่กำหนด ไม่พบขั้นตอนบังคับล็อกอิน cloud ใน startup

- **ต้องตรวจต่อ** — ยังไม่มีหลักฐานการเฝ้าดู network ตอน idle เพื่อยืนยันว่าไม่มี telemetry หรือ sync นอกคำสั่ง ขอบเขตไม่รวม installer, signing และ VM
- **หลักฐาน** — [model.rs:815](../native/model.rs#L815) · [main.rs:5226](../native/main.rs#L5226) · [git_remote.rs:15](../native/git_remote.rs#L15) · [CLAUDE.md:3](../CLAUDE.md#L3)

<a id="section-02"></a>

### 02 · ข้อมูลในเครื่อง การย้าย และกู้คืน

**[02.1](0-index.md#L14) · ปรับโค้ด** — มี JSON, NeDB, การแปลงลำดับและ topology, tabs, flags, asset, environment, cookie และ history ตรวจ UUID ซ้ำและ parent cycle ตัวอ่าน legacy จำกัดความลึก 512 และขนาดไฟล์

- **แก้ในแอป** — เปลี่ยนการเดินโครงสร้าง legacy จาก 64 เป็น 512 ระดับ ตรวจวงจรและจำกัดขนาดเส้นทางที่ขยาย [legacy.rs:1352](../native/legacy.rs#L1352) · [transfer.rs:530](../native/transfer.rs#L530)

- **ต้องตรวจต่อ** — เทียบ bytes และ ID remap ของข้อมูลเดิม รวม orphan, parent ผิดชนิด, path escape, ไฟล์เสีย และสถานะ payload ที่ README ระบุว่าข้าม
- **หลักฐาน** — [legacy.rs:108](../native/legacy.rs#L108) · [legacy.rs:590](../native/legacy.rs#L590) · [legacy.rs:1329](../native/legacy.rs#L1329) · [legacy.rs:1962](../native/legacy.rs#L1962) · [model.rs:642](../native/model.rs#L642) · [model.rs:767](../native/model.rs#L767) · [README.md:41](../README.md#L41)

**[02.2](0-index.md#L15) · พบโค้ด** — ล็อกโปรไฟล์ ตรวจ base และ backup ก่อน stage/replace มี journal และ review ก่อนใช้ข้อมูลที่ย้ายมา การ Apply ยังต้อง Save เพื่อเขียนลงดิสก์

- **ต้องตรวจต่อ** — ต้องยืนยัน atomicity ร่วมกับ cookie และ asset เมื่อ disk full, ไฟดับ, primary หายหรือเสีย และ journal ค้างหลัง Save
- **หลักฐาน** — [model.rs:364](../native/model.rs#L364) · [model.rs:484](../native/model.rs#L484) · [model.rs:854](../native/model.rs#L854) · [journal.rs:31](../native/journal.rs#L31) · [journal.rs:107](../native/journal.rs#L107) · [main.rs:3962](../native/main.rs#L3962)

**[02.3](0-index.md#L16) · ปรับโค้ด** — finish_job เทียบตัวงานด้วย Arc::ptr_eq ชุดข้อมูล import ตรวจ fingerprint ก่อนใช้ มี guard เพิ่มสำหรับ schema และ callback บางชนิด ตรวจ Auth, headers, ค่าลงนาม, session token และ environment ของเจ้าของก่อนส่งผลเข้าแอปหรือเรียกผลพื้นหลังกลับมา [main.rs:200](../native/main.rs#L200) · [main.rs:1188](../native/main.rs#L1188)

- **ต้องตรวจต่อ** — ต้องพิสูจน์การ retire งานจริงเมื่อเปลี่ยน workspace ใช้ ID ซ้ำ ลบ ปิด picker หรือลูก process ค้าง และเปิดใหม่โดยไม่ replay
- **หลักฐาน** — [main.rs:1116](../native/main.rs#L1116) · [main.rs:1550](../native/main.rs#L1550) · [main.rs:2295](../native/main.rs#L2295) · [main.rs:2830](../native/main.rs#L2830) · [main.rs:3962](../native/main.rs#L3962)

**[02.4](0-index.md#L17) · ปรับโค้ด** — Portable JSON ใช้ตัวตรวจเดียวกับ Git และตัด Auth มีการปิดบัง preview ส่วน Export JSON แยกคำสั่งและอาจมี credentials ที่กรอกเอง

- **แก้ในแอป** — เพิ่มการตรวจ Bearer, Basic, คู่ชื่อกับค่าที่มีข้อมูลลับและ JSON ใน Base64 ก่อนส่งออกแบบ portable [git.rs:469](../native/git.rs#L469) · [git.rs:507](../native/git.rs#L507)

- **ต้องตรวจต่อ** — ไม่มีหลักฐานว่าแยก secret ในข้อความอิสระ ไฟล์ opaque, error, paths หรือ log ได้ทุกกรณี ต้องเทียบค่าจำลองก่อนและหลัง export ทั้งสองชนิด
- **หลักฐาน** — [git.rs:257](../native/git.rs#L257) · [git.rs:573](../native/git.rs#L573) · [review.rs:54](../native/review.rs#L54) · [main.rs:3530](../native/main.rs#L3530) · [main.rs:3918](../native/main.rs#L3918) · [README.md:315](../README.md#L315)

<a id="section-03"></a>

### 03 · Workspace และ editor

**[03.1](0-index.md#L21) · ปรับโค้ด** — แยกสี sidebar, editor, response, focus และตัวแบ่งเป็น Palette กลางสำหรับ Light/Dark/Nocturne มีการตั้งชื่อปุ่มสำหรับ UI Automation และบอกว่ากำลังเลือกประวัติรายการใด

- **แก้ในแอป** — เพิ่ม Nocturne เป็นชุดสีแยกจาก Dark และ Light บันทึกตัวเลือกในโปรไฟล์และอ่านชื่อจาก legacy [theme.rs:17](../native/theme.rs#L17) · [main.rs:2715](../native/main.rs#L2715) · [model.rs:195](../native/model.rs#L195)

- **ต้องตรวจต่อ** — ไม่พบค่าต้นแบบ Nocturne ใน registry ธีมเดิม จึงออกแบบชุดสีใหม่ ต้องเทียบ visual reference และสถานะ validation, loading, focus และ disabled ทุก panel
- **หลักฐาน** — [theme.rs:3](../native/theme.rs#L3) · [main.rs:397](../native/main.rs#L397) · [main.rs:4386](../native/main.rs#L4386) · [main.rs:4467](../native/main.rs#L4467) · [accessibility.rs:460](../native/accessibility.rs#L460)

**[03.2](0-index.md#L22) · ปรับโค้ด** — มีสร้าง ย้าย เรียง ย่อ ค้นหา ปักหมุด คัดลอกกลุ่มพร้อม remap และยืนยันก่อนลบ กลุ่มใหม่สร้างพร้อม request แรก โฟลเดอร์ใหม่จำกัด 512 ระดับ

- **แก้ในแอป** — ใช้เพดาน 512 ระดับร่วมกันเมื่อตั้งชื่อ ย้ายกลุ่มพร้อมลูก นำเข้า และบันทึก [groups.rs:170](../native/groups.rs#L170) · [groups.rs:351](../native/groups.rs#L351) · [model.rs:503](../native/model.rs#L503)

- **ต้องตรวจต่อ** — ยืนยันการย้ายข้ามกลุ่มและคง tabs, IDs, response references, payload ที่คัดลอก และ Cancel delete ระหว่างงาน กลุ่มว่างไม่มีตัวแทนอิสระ
- **หลักฐาน** — [groups.rs:62](../native/groups.rs#L62) · [groups.rs:158](../native/groups.rs#L158) · [groups.rs:213](../native/groups.rs#L213) · [groups.rs:283](../native/groups.rs#L283) · [main.rs:3515](../native/main.rs#L3515) · [main.rs:4507](../native/main.rs#L4507)

**[03.3](0-index.md#L23) · พบโค้ด** — Input ร่วม มี Rows/Bulk edit, picker, completion, clipboard และ editor ผลลัพธ์อ่านอย่างเดียว มีการปรับ split, zoom และ layout เมื่อกว้างต่ำกว่า 970

- **ต้องตรวจต่อ** — ยังขาดผลเทียบที่ 1440, 900, 760 ทั้งสองธีมและหลาย DPI รวม Tab, Shift+Tab, caret, scroll, focus หลังเปลี่ยนเจ้าของ
- **หลักฐาน** — [main.rs:779](../native/main.rs#L779) · [main.rs:1682](../native/main.rs#L1682) · [main.rs:4454](../native/main.rs#L4454) · [main.rs:5036](../native/main.rs#L5036) · [main.rs:5111](../native/main.rs#L5111) · [accessibility.rs:382](../native/accessibility.rs#L382)

<a id="section-04"></a>

### 04 · HTTP, request body และ response

**[04.1](0-index.md#L27) · ปรับโค้ด** — รองรับ custom method, fragment, query และแถวซ้ำ/ปิด ตรวจ header ที่ชื่อซ้ำคั่นด้วยชื่ออื่นแบบไม่สนตัวพิมพ์และเลือกเส้นทาง exact เมื่อเข้ากันได้ หากรักษาลำดับไม่ได้จะปฏิเสธก่อนส่ง

- **แก้ในแอป** — รักษาตำแหน่ง Host ที่ตรงกับ URL ในโหมด exact และปฏิเสธค่า Host ซ้ำหรือขัดกัน [http_ordered.rs:201](../native/http_ordered.rs#L201)

- **ต้องตรวจต่อ** — ตรวจ X-A, X-B, X-A บน direct HTTP/1.1 ที่ปิด proxy และ redirects สำหรับ HTTPS ต้องกำหนด http=1.1 เทียบ wire หลังแก้ URL, Bulk, Extract query, OpenAPI, export และ reopen
- **หลักฐาน** — [http.rs:187](../native/http.rs#L187) · [http.rs:296](../native/http.rs#L296) · [http_ordered.rs:41](../native/http_ordered.rs#L41) · [ordered_rows.rs:6](../native/ordered_rows.rs#L6) · [rows.rs:120](../native/rows.rs#L120) · [rows.rs:243](../native/rows.rs#L243) · [transfer.rs:2870](../native/transfer.rs#L2870)

**[04.2](0-index.md#L28) · พบโค้ด** — แยก none, text, JSON, XML, form, multipart, binary, GraphQL และไฟล์ที่เลือก มีการสร้าง multipart framing และตรวจขนาด

- **ต้องตรวจต่อ** — เทียบ bytes บน wire สำหรับ NUL, Unicode, duplicate fields, filename, encoder และ per-part headers รวม malformed input กับไฟล์หายก่อนส่ง
- **หลักฐาน** — [http.rs:339](../native/http.rs#L339) · [http.rs:1587](../native/http.rs#L1587) · [http.rs:1672](../native/http.rs#L1672) · [http.rs:1745](../native/http.rs#L1745) · [files.rs:76](../native/files.rs#L76) · [files.rs:340](../native/files.rs#L340)

**[04.3](0-index.md#L29) · ปรับโค้ด** — History เก็บเวลาและกรองตาม request ได้ แสดง status, timing, headers และ network ก่อนแสดงผลสดและผลสุดท้ายตรวจ ID, URL, query, method, protocol, collection, folder และ environment เทียบกับคำขอที่เริ่มส่ง การคัดลอกผลสดตรวจเจ้าของเดียวกับ preview ส่วน Network แสดง trailer แยกจาก headers และปิดบังค่าของชื่อที่จัดว่าลับ [main.rs:2360](../native/main.rs#L2360) · [http.rs:682](../native/http.rs#L682)

- **ต้องตรวจต่อ** — ตรวจ Cancel/timeout และการเปลี่ยน URL ขณะส่ง สลับแท็บระหว่างดู History ล้าง A ขณะดู B ผล private ที่ไม่ลงดิสก์ และเปิดซ้ำหลัง Save
- **หลักฐาน** — [main.rs:198](../native/main.rs#L198) · [main.rs:805](../native/main.rs#L805) · [main.rs:994](../native/main.rs#L994) · [main.rs:1116](../native/main.rs#L1116) · [main.rs:3645](../native/main.rs#L3645) · [main.rs:3671](../native/main.rs#L3671) · [model.rs:569](../native/model.rs#L569)

**[04.4](0-index.md#L30) · ปรับโค้ด** — มี Raw/Format, JSONPath, XPath และ namespace, HTML แบบข้อความ inert, CSV, image/audio/PDF, multipart และ charset ตัด preview 128 KiB ตามขอบอักขระ Save ผ่านไฟล์ชั่วคราว ไม่ทับปลายทาง

- **แก้ในแอป** — Copy Base64 เก็บไบต์ UTF-8 ของข้อความที่มี NUL ส่วน Save file ยังใช้ข้อมูลต้นฉบับ [main.rs:4405](../native/main.rs#L4405)

- **ต้องตรวจต่อ** — เทียบผลถอด Base64 ของข้อความที่มี NUL กับค่าในมุมมอง ทวน UTF-16 pair, download name, encoding, byte-for-byte หลัง reopen, Cancel, กดซ้ำและ feedback ของเจ้าของเดิม
- **หลักฐาน** — [response.rs:70](../native/response.rs#L70) · [response.rs:296](../native/response.rs#L296) · [response.rs:713](../native/response.rs#L713) · [response.rs:922](../native/response.rs#L922) · [response.rs:1208](../native/response.rs#L1208) · [response.rs:1365](../native/response.rs#L1365) · [main.rs:4300](../native/main.rs#L4300) · [main.rs:4930](../native/main.rs#L4930) · [clipboard.rs:24](../native/clipboard.rs#L24)

<a id="section-05"></a>

### 05 · Transport, cookies, proxy และ TLS

**[05.1](0-index.md#L34) · ปรับโค้ด** — มี HTTP version, compression, timeout, resolve/connect-to, IP, proxy bypass และ timeline นโยบายหยุดเมื่อข้าม origin, URL ฝัง credentials, signed request หรือเกิน hop กำหนดเวลาเชื่อมต่อ ขนาดรับข้อมูล จำนวนครั้งที่ส่งซ้ำ และเวลารอได้ การรอและการส่งซ้ำอยู่ภายใน timeout เดียวและหยุดเมื่อ Cancel [http.rs:218](../native/http.rs#L218) · [http.rs:263](../native/http.rs#L263)

- **แก้ในแอป** — เส้นทาง exact ใช้ resolve และลำดับ IP โดยคงชื่อปลายทาง TLS และไม่ย้อนกลับไปใช้ DNS หากกำหนด IP ไว้ [http_ordered.rs:117](../native/http_ordered.rs#L117) · [http_ordered.rs:254](../native/http_ordered.rs#L254)

- **ต้องตรวจต่อ** — ตรวจ ALPN, suppression และ NO_PROXY บน wire รวม 301/302/303 เทียบ 307/308, malformed response และการกัน auth/cookie ข้าม origin
- **หลักฐาน** — [http.rs:53](../native/http.rs#L53) · [http.rs:768](../native/http.rs#L768) · [http.rs:940](../native/http.rs#L940) · [http.rs:976](../native/http.rs#L976) · [http.rs:1109](../native/http.rs#L1109) · [README.md:97](../README.md#L97)

**[05.2](0-index.md#L35) · พบโค้ด** — ใช้ jar ต่อ collection, retire เมื่อถูกลบ, manual header, snapshot, discard session และจัดการ cookie ตาม URL มีทาง restore, migrate และ template

- **ต้องตรวจต่อ** — ยืนยัน domain/path/secure, expiry, deletion, redirect/stream, การคืนค่าและสร้าง owner ใช้ ID เดิมเมื่อบันทึกไม่สำเร็จ
- **หลักฐาน** — [cookies.rs:75](../native/cookies.rs#L75) · [cookies.rs:130](../native/cookies.rs#L130) · [cookies.rs:173](../native/cookies.rs#L173) · [cookies.rs:258](../native/cookies.rs#L258) · [cookies.rs:280](../native/cookies.rs#L280) · [legacy.rs:1038](../native/legacy.rs#L1038) · [main.rs:3287](../native/main.rs#L3287)

**[05.3](0-index.md#L36) · ปรับโค้ด** — มี HTTP/HTTPS/SOCKS, Basic, Digest และ Windows CONNECT แบบ Digest/NTLM/Negotiate ตามเส้นทาง การ challenge บางแบบต้องใช้ HTTP/1.1 และ body ที่ส่งซ้ำได้

- **แก้ในแอป** — Digest บน WinHTTP CONNECT รับ proxy แบบ IP ได้ ส่วน NTLM และ Negotiate ยังต้องใช้ชื่อโฮสต์ [winhttp.rs:96](../native/winhttp.rs#L96)

- **ต้องตรวจต่อ** — ตรวจ handshake, local/remote DNS และแยก Proxy-Authorization จาก origin รวมข้อจำกัด redirect, host override, schema และ scripts ของเส้นทางพิเศษ
- **หลักฐาน** — [http.rs:292](../native/http.rs#L292) · [http.rs:1350](../native/http.rs#L1350) · [http_proxy.rs:89](../native/http_proxy.rs#L89) · [proxy_digest.rs:1](../native/proxy_digest.rs#L1) · [winhttp.rs:1](../native/winhttp.rs#L1) · [README.md:101](../README.md#L101)

**[05.4](0-index.md#L37) · ปรับโค้ด** — มี Windows roots, custom CA, CRL จากไฟล์, TLS 1.2–1.3 และ PEM/PKCS#12 ผูก host:port เส้นทาง WinHTTP CONNECT มีข้อจำกัดเรื่อง custom trust และ client identity

- **แก้ในแอป** — เพิ่ม winhttp_revocation=on สำหรับตรวจการเพิกถอนใบรับรองผ่าน Windows โดยยังบังคับตรวจ trust [winhttp.rs:243](../native/winhttp.rs#L243) · [winhttp.rs:415](../native/winhttp.rs#L415)

- **ต้องตรวจต่อ** — แยกผลตาม HTTP, GraphQL, WS, SSE และ gRPC สำหรับ mTLS สำเร็จ, host mismatch, หมดอายุ, ไม่ถูกเชื่อถือ, invalid key, revocation และ Cancel ระหว่างอ่าน
- **หลักฐาน** — [tls.rs:60](../native/tls.rs#L60) · [identity.rs:88](../native/identity.rs#L88) · [windows_roots.rs:1](../native/windows_roots.rs#L1) · [grpc_transport.rs:247](../native/grpc_transport.rs#L247) · [README.md:104](../README.md#L104)

<a id="section-06"></a>

### 06 · Request authentication

**[06.1](0-index.md#L41) · พบโค้ด** — มี None, Basic, Bearer, API key, Digest, OAuth1/2, AWS SigV4, Hawk, ASAP, NTLM และ netrc โดย manual Authorization มาก่อน session และ signer

- **ต้องตรวจต่อ** — ต้องเทียบ serializer เดิมสำหรับ empty/missing, encoding, redirects, challenge, expiry และตรวจการปิดบัง error เมื่อ provider หรือการเซ็นล้มเหลว
- **หลักฐาน** — [render.rs:265](../native/render.rs#L265) · [signing.rs:25](../native/signing.rs#L25) · [auth.rs:57](../native/auth.rs#L57) · [netrc.rs:143](../native/netrc.rs#L143) · [http.rs:292](../native/http.rs#L292) · [README.md:114](../README.md#L114)

**[06.2](0-index.md#L42) · ปรับโค้ด** — มี Digest stale/qop/charset/proof, OAuth1 HMAC และ NO_PREFIX, SigV4 แบบ header, Hawk hash/ext, ASAP ES512, Windows handshake และ netrc machine/default ตรวจ proof จาก trailer โดยไม่คัดลอกค่าไปยัง headers ที่บันทึกใน History [digest.rs:356](../native/digest.rs#L356) · [http.rs:702](../native/http.rs#L702)

- **แก้ในแอป** — รวม proof จาก header และ trailer ก่อนตรวจ rspauth ทั้ง origin และ proxy โดยอ่าน body ครั้งเดียว [digest.rs:357](../native/digest.rs#L357) · [proxy_digest.rs:74](../native/proxy_digest.rs#L74)

- **ต้องตรวจต่อ** — ทวน proof ที่ส่งเฉพาะ trailer และกรณีค่าซ้ำขัดกัน ตรวจ vectors เดิมสำหรับลำดับพารามิเตอร์, canonical URI, scoped headers, token, payload และการใช้ connection เดิม
- **หลักฐาน** — [digest.rs:210](../native/digest.rs#L210) · [signing.rs:303](../native/signing.rs#L303) · [signing.rs:419](../native/signing.rs#L419) · [signing.rs:525](../native/signing.rs#L525) · [asap.rs:241](../native/asap.rs#L241) · [winhttp.rs:1](../native/winhttp.rs#L1) · [netrc.rs:143](../native/netrc.rs#L143) · [README.md:130](../README.md#L130)

**[06.3](0-index.md#L43) · ปรับโค้ด** — มี client credentials, password, code/PKCE, implicit, token exchange และ refresh ผ่าน browser หรือ token endpoint มี state, loopback และ scope ของ token ตามเจ้าของและ origin

- **แก้ในแอป** — หลัง refresh ให้ทำคำสั่งเดิมต่อได้ทั้ง Send, Send raw query ที่ยืนยันแล้ว, Schema และ Schema + metadata เมื่อเจ้าของและค่าที่เกี่ยวข้องยังตรงกัน [main.rs:1531](../native/main.rs#L1531) · [main.rs:3645](../native/main.rs#L3645)

- **ต้องตรวจต่อ** — Refresh on Send ใช้กับคำสั่งของ request ที่เปิดอยู่เท่านั้น ตรวจ consent สำเร็จและปฏิเสธ, timeout, refresh ซ้อน, ปิด/ลบ/เปลี่ยนเจ้าของระหว่าง login และป้องกัน token ผิด origin
- **หลักฐาน** — [auth.rs:71](../native/auth.rs#L71) · [auth.rs:300](../native/auth.rs#L300) · [browser_auth.rs:159](../native/browser_auth.rs#L159) · [browser_auth.rs:351](../native/browser_auth.rs#L351) · [model.rs:266](../native/model.rs#L266) · [main.rs:1479](../native/main.rs#L1479) · [README.md:148](../README.md#L148)

<a id="section-07"></a>

### 07 · Environment และ built-in templates

**[07.1](0-index.md#L47) · พบโค้ด** — เรียง Global → Collection → Folder → Environment → Private มี origin, recursive rendering, dot/bracket, quoted keys และ index ตรวจค่าใน picker ก่อนแทรก

- **ต้องตรวจต่อ** — ตรวจ escaped key, JSON interpolation ซ้ำสองรอบ, delimiter เสีย, ลบ environment และ stale completion หลังสลับ collection
- **หลักฐาน** — [model.rs:329](../native/model.rs#L329) · [model.rs:447](../native/model.rs#L447) · [templates.rs:1500](../native/templates.rs#L1500) · [render.rs:167](../native/render.rs#L167) · [main.rs:1682](../native/main.rs#L1682) · [main.rs:2670](../native/main.rs#L2670)

**[07.2](0-index.md#L48) · ปรับโค้ด** — ตัวเลือก response ใช้ทุกคู่เจ้าของและ environment ที่ยังมีสิทธิ์ใน History ค้นหาก่อนแบ่งหน้า 50 รายการ และใช้เงื่อนไขเดียวกับการ render เพื่อกันผลที่ล้มเหลว มี snapshot, บล็อก, tags และ filters ใน Rust รักษาชนิดข้อมูลระหว่าง filter โดย length นับสมาชิก array และ key ของ object และ default แยกค่าที่หายไปจาก false, 0 และ null [templates.rs:1024](../native/templates.rs#L1024) · [render.rs:614](../native/render.rs#L614)

- **แก้ในแอป** — ยกเลิกการตัดที่ 128 ชื่อและเพดานราย object หรือ array ตัวเลือกใช้พื้นที่รวม 8 MiB และอ่าน JSON รวม 4 MiB [templates.rs:1500](../native/templates.rs#L1500)

- **ต้องตรวจต่อ** — เทียบ Nunjucks และ built-ins เดิม รวม file, OS, date, UUID, hash, Base64, cookie, prompt, cycle, recursion, OAuth และ stream ข้าม collection เมื่อผลล่าสุดถูกยกเลิก
- **หลักฐาน** — [templates.rs:1389](../native/templates.rs#L1389) · [main.rs:1682](../native/main.rs#L1682) · [main.rs:4694](../native/main.rs#L4694) · [render.rs:5](../native/render.rs#L5) · [render.rs:412](../native/render.rs#L412) · [render.rs:748](../native/render.rs#L748) · [blocks.rs:12](../native/blocks.rs#L12)

**[07.3](0-index.md#L49) · พบโค้ด** — built-ins ใช้ Rust และผูกค่าที่อนุญาตกับ session ส่วน script ผ่าน Bun ใน AppContainer และ broker ของ host

- **ต้องตรวจต่อ** — ยืนยันการจำกัด file/OS ต่อ owner และตรวจ CPU, memory, output, เวลารอ, event drain และ worker exit ร่วมกับข้อ 12.2
- **หลักฐาน** — [main.rs:2375](../native/main.rs#L2375) · [render.rs:656](../native/render.rs#L656) · [runner.rs:1120](../native/runner.rs#L1120) · [sandbox.rs:553](../native/sandbox.rs#L553) · [sandbox.rs:998](../native/sandbox.rs#L998) · [runner_script.js:22](../native/runner_script.js#L22)

<a id="section-08"></a>

### 08 · GraphQL

**[08.1](0-index.md#L53) · พบโค้ด** — ใช้ HTTP เดียวกันสำหรับ query, variables, operationName มี introspection, SDL/JSON, cache, operation picker, Complete, docs, Ctrl-click/F12 และ keyboard navigation

- **ต้องตรวจต่อ** — ตรวจตัวแปรแบบ list/non-null และ reference ของ interface/union รวม focus, caret และขนาด pane หลัง navigate
- **หลักฐาน** — [http.rs:339](../native/http.rs#L339) · [schema.rs:45](../native/schema.rs#L45) · [schema.rs:87](../native/schema.rs#L87) · [main.rs:3029](../native/main.rs#L3029) · [main.rs:3146](../native/main.rs#L3146) · [README.md:180](../README.md#L180)

**[08.2](0-index.md#L54) · ปรับโค้ด** — Send ตรวจ grammar, selection และ variables หลัง render ส่วน Send raw query ต้องยืนยันใหม่ทุกครั้งและยังตรวจ envelope การสร้างคำสั่ง cURL/PowerShell รองรับ query ดิบ Guard ของ introspection ตรวจ owner และ schema identity ตรวจ subscription ให้เหลือ root field เดียวหลังรวม fragment และปฏิเสธ introspection ที่ root [graphql.rs:1014](../native/graphql.rs#L1014)

- **แก้ในแอป** — แยก directive บน variable definition มาตรวจตำแหน่งและอาร์กิวเมนต์คงที่ ตรวจซ้ำกับ schema เมื่อ lint และส่งเอกสารเดิม [graphql_variables.rs:7](../native/graphql_variables.rs#L7) · [graphql.rs:473](../native/graphql.rs#L473) · [graphql.rs:937](../native/graphql.rs#L937)

- **ต้องตรวจต่อ** — ตรวจเอกสารผิดรูปแบบ, variables, หลาย operations และ directive บน variable definition รวม object ซ้อนและอาร์กิวเมนต์ซ้ำ เทียบ auth/TLS, Cancel, refresh ซ้อนและแก้ endpoint/env ระหว่างงาน
- **หลักฐาน** — [graphql.rs:321](../native/graphql.rs#L321) · [http.rs:1642](../native/http.rs#L1642) · [main.rs:1116](../native/main.rs#L1116) · [main.rs:3612](../native/main.rs#L3612) · [main.rs:4817](../native/main.rs#L4817) · [transfer.rs:4746](../native/transfer.rs#L4746)

<a id="section-09"></a>

### 09 · WebSocket และ SSE

**[09.1](0-index.md#L58) · พบโค้ด** — WebSocket มี text/JSON/binary, Ping/Pong/Close, compression, fragmentation, queue 16, timeout และ local ACK ข้อความและ Ping ตรวจ owner กับ connection settings ก่อนเข้าคิว ส่วน Close ยังปิดการเชื่อมต่อเดิมได้ มี Duplicate และ import/export JSON Lines

- **ต้องตรวจต่อ** — ยืนยัน backpressure, partial write, แก้ URL แล้วส่งข้อความที่ไม่มี template, ปิดระหว่าง send, delete, disconnect และ reopen โดยไม่มี replay
- **หลักฐาน** — [stream.rs:49](../native/stream.rs#L49) · [stream.rs:699](../native/stream.rs#L699) · [ws_compression.rs:22](../native/ws_compression.rs#L22) · [main.rs:2202](../native/main.rs#L2202) · [main.rs:2906](../native/main.rs#L2906) · [main.rs:2936](../native/main.rs#L2936)

**[09.2](0-index.md#L59) · พบโค้ด** — SSE parser รองรับ event/id/retry/comments, limit ต่อ event 2 MiB และเก็บ prefix มีทาง reconnect แบบเลือกเปิดและ Last-Event-ID ผลล้มเหลวถูกกันจาก tags

- **ต้องตรวจต่อ** — ตรวจ UTF-8 และ CR/LF/CRLF ข้าม chunk กับ EOF กลาง event รวม idle timeout, oversize, auth/cookie ระหว่าง redirect และ reconnect และการปล่อย dependency ที่รอ
- **หลักฐาน** — [stream.rs:790](../native/stream.rs#L790) · [stream.rs:894](../native/stream.rs#L894) · [stream.rs:1156](../native/stream.rs#L1156) · [render.rs:5](../native/render.rs#L5) · [README.md:194](../README.md#L194)

**[09.3](0-index.md#L60) · ปรับโค้ด** — preview ล่าสุด 100 รายการภายใน 8 MiB เก็บ transcript 10,000 รายการภายใน 20 MiB มี marker, filter, pause/follow, Copy/Save และอ่าน legacy gzip

- **แก้ในแอป** — คิดพื้นที่ marker ตามจำนวนไบต์จริง แถวใหญ่เกินเพดานไม่เบียดแถวเก่าที่ยังเก็บได้ [stream.rs:263](../native/stream.rs#L263) · [stream.rs:315](../native/stream.rs#L315)

- **ต้องตรวจต่อ** — สำเนาเต็มจำกัดเฉพาะข้อมูลที่ยังอยู่ใน retention ตรวจจำนวน byte ของ marker, slow consumer, ข้อความเกินขนาด, suspend และสลับ owner ขณะดู History
- **หลักฐาน** — [stream.rs:37](../native/stream.rs#L37) · [stream.rs:187](../native/stream.rs#L187) · [stream.rs:306](../native/stream.rs#L306) · [legacy.rs:2261](../native/legacy.rs#L2261) · [main.rs:4300](../native/main.rs#L4300) · [README.md:186](../README.md#L186)

<a id="section-10"></a>

### 10 · gRPC schema, calls และ service config

**[10.1](0-index.md#L64) · พบโค้ด** — มี review เพิ่ม แทนที่ ลบ เรียง include และ reflection v1/v1alpha พร้อม dependency discovery จำกัด 256 sources, 2 MiB ต่อไฟล์, 8 MiB schema, 4,096 methods/queries, 1,024 reflection files/services

- **ต้องตรวจต่อ** — ตรวจค่าพอดีและเกินขอบ, common types, include ซ้อน, revalidation เมื่อเปลี่ยนลำดับหรือ env และ method ที่สร้าง example ไม่สำเร็จ
- **หลักฐาน** — [protos.rs:63](../native/protos.rs#L63) · [protos.rs:127](../native/protos.rs#L127) · [grpc.rs:75](../native/grpc.rs#L75) · [grpc.rs:1934](../native/grpc.rs#L1934) · [reflection.rs:28](../native/reflection.rs#L28) · [main.rs:2830](../native/main.rs#L2830)

**[10.2](0-index.md#L65) · ปรับโค้ด** — รองรับ unary/server/client/bidi, Commit/EOF, metadata/trailers, Sent, history, template และ JSON modes โดย Legacy แบบ inline ใช้ string ส่วน reflection ใช้ Long และจำกัดผล Legacy แบบ reflection ที่ 20 MiB จำกัดขนาด JSON ขณะเขียนทั้ง ProtoJSON และ Legacy และรักษาข้อความก่อนหน้าที่รับครบเมื่อข้อความถัดไปเกินงบ [grpc.rs:2538](../native/grpc.rs#L2538) · [grpc.rs:3245](../native/grpc.rs#L3245)

- **แก้ในแอป** — ผล Legacy Long จาก reflection ใช้ขอบเขตข้อความ 20 MiB ร่วมกับงบประมวลผล แทนเพดานเฉพาะ 2 MiB [grpc.rs:2529](../native/grpc.rs#L2529)

- **ต้องตรวจต่อ** — เทียบ schema สองแหล่งสำหรับ numeric coercion, bytes, maps/defaults, Any/WKT, oneof, extensions, unknown/required, duplicate/binary metadata และการไม่แก้ saved body เมื่อสลับโหมด
- **หลักฐาน** — [grpc.rs:93](../native/grpc.rs#L93) · [grpc.rs:376](../native/grpc.rs#L376) · [grpc.rs:2515](../native/grpc.rs#L2515) · [grpc.rs:3395](../native/grpc.rs#L3395) · [main.rs:2124](../native/main.rs#L2124) · [README.md:202](../README.md#L202)

**[10.3](0-index.md#L66) · พบโค้ด** — มี readiness หลัง SETTINGS, metadata 128 แถว/256 KiB, ACK 30 วินาที, ข้อความ 20 MiB, depth 64 และ status normalization เพิ่มตัวอ่าน gzip หลายสมาชิกสำหรับ RPC ที่เจรจา gzip แล้ว รองรับทั้งข้อความบีบอัดและข้อความปกติใน stream เดียว

- **ต้องตรวจต่อ** — ตรวจ gzip ข้ามเฟรม ข้อมูลเสียและผลรวมเกินเพดาน ตรวจ deflate, deadline แยก schema, raw flags, trailers-only, status/details, HTTP fallback, EOF, held ACK, reset และ Cancel ครบสี่ RPC
- **หลักฐาน** — [grpc_transport.rs:747](../native/grpc_transport.rs#L747) · [grpc.rs:526](../native/grpc.rs#L526) · [grpc.rs:848](../native/grpc.rs#L848) · [grpc.rs:975](../native/grpc.rs#L975) · [grpc.rs:1026](../native/grpc.rs#L1026) · [grpc.rs:1151](../native/grpc.rs#L1151) · [grpc.rs:1282](../native/grpc.rs#L1282)

**[10.4](0-index.md#L67) · ปรับโค้ด** — มี DNS/TXT, endpoint cache, proxy/TLS, pick_first, round_robin, weighted RR, outlier, ORCA/OOB, retry, throttle, pushback และ wait-for-ready งบ replay 1 MiB ต่อ call/16 MiB รวม Hedging จำกัด unary และ live ไม่รับ retry/hedge

- **แก้ในแอป** — เพิ่ม retry สำหรับ server streaming แบบไม่ live เฉพาะก่อนรับ initial headers ตาม policy และงบ replay [grpc.rs:223](../native/grpc.rs#L223) · [grpc.rs:919](../native/grpc.rs#L919)

- **ต้องตรวจต่อ** — ทวน policy ที่ต้องรองรับกับข้อมูลเดิมและพิสูจน์ DNS/member changes, READY loss, resolver ค้าง, initial connect failure, freshness, ejection/re-admission, malformed policy/ORCA และคืน connection หลัง Cancel
- **หลักฐาน** — [grpc.rs:81](../native/grpc.rs#L81) · [grpc.rs:150](../native/grpc.rs#L150) · [grpc.rs:341](../native/grpc.rs#L341) · [grpc_session.rs:14](../native/grpc_session.rs#L14) · [grpc_policy.rs:707](../native/grpc_policy.rs#L707) · [grpc_policy.rs:866](../native/grpc_policy.rs#L866) · [grpc_policy.rs:1389](../native/grpc_policy.rs#L1389) · [grpc_dns.rs:1](../native/grpc_dns.rs#L1)

<a id="section-11"></a>

### 11 · Import, export และ API Design

**[11.1](0-index.md#L71) · ปรับโค้ด** — มี review และ additive apply สำหรับ native JSON/YAML, legacy, HAR, Postman, OpenAPI, WSDL/XSD และ Hoppscotch แยก environment, selected files, cookies และ history ตามรูปแบบ เก็บ imported hooks ใน session

- **แก้ในแอป** — เดินโฟลเดอร์ Postman และ Hoppscotch แบบวนซ้ำหลัง parse ตรวจ query ซ้ำกับ endpoint และนำแถวที่ปิดออกก่อนส่ง ตัวอ่าน JSON ยังมีเพดาน nesting ของตัวเอง [transfer.rs:884](../native/transfer.rs#L884) · [transfer.rs:1410](../native/transfer.rs#L1410) · [transfer.rs:1615](../native/transfer.rs#L1615) · [runner.rs:185](../native/runner.rs#L185)

- **ต้องตรวจต่อ** — เทียบ bytes, order, owner remap, privacy และ auth ต่อ format ตรวจ malformed/unsupported ไม่แก้ workspace, assets ต้องเลือกเอง และ hooks ไม่รันเอง
- **หลักฐาน** — [transfer.rs:16](../native/transfer.rs#L16) · [transfer.rs:248](../native/transfer.rs#L248) · [transfer.rs:791](../native/transfer.rs#L791) · [transfer.rs:1152](../native/transfer.rs#L1152) · [transfer.rs:1352](../native/transfer.rs#L1352) · [main.rs:3962](../native/main.rs#L3962) · [main.rs:4124](../native/main.rs#L4124) · [main.rs:4862](../native/main.rs#L4862)

**[11.2](0-index.md#L72) · ปรับโค้ด** — มีตัวอ่านคำสั่งและไฟล์ที่เลือก, quoting, ANSI-C, URL glob, options, multipart, cookie และ network flags สร้าง shell/PowerShell จาก public values ปฏิเสธ private response จำกัด 10,000 URL ภายในงบขยาย 32 MiB และ body 20 MiB อ่านและส่งออก --connect-timeout, --max-filesize, --retry และ --retry-delay พร้อมคำเตือนในหน้าทบทวน ยอมรับ --path-as-is เมื่อ path ไม่ถูกเปลี่ยน [curl.rs:361](../native/curl.rs#L361) · [curl.rs:725](../native/curl.rs#L725) · [curl.rs:1324](../native/curl.rs#L1324) · [review.rs:23](../native/review.rs#L23)

- **แก้ในแอป** — ขยาย URL glob จาก 256 เป็น 10,000 คำขอ โดยตรวจขนาดรวมก่อนกระจาย body และตัวเลือก [curl.rs:1127](../native/curl.rs#L1127) · [curl.rs:1403](../native/curl.rs#L1403)

- **ต้องตรวจต่อ** — ทวน clipboard/config/stdin, dot segments, method toggles, proxy/TLS, retry, range, part headers/encoder และ invalid flags เทียบ byte echo ของคำสั่งทั้งสองแบบบน Windows
- **หลักฐาน** — [curl.rs:6](../native/curl.rs#L6) · [curl.rs:212](../native/curl.rs#L212) · [curl.rs:542](../native/curl.rs#L542) · [curl.rs:1151](../native/curl.rs#L1151) · [curl.rs:1255](../native/curl.rs#L1255) · [curl.rs:1507](../native/curl.rs#L1507) · [transfer.rs:4578](../native/transfer.rs#L4578) · [main.rs:3914](../native/main.rs#L3914) · [README.md:261](../README.md#L261)

**[11.3](0-index.md#L73) · ปรับโค้ด** — มี format, lint Structural/Recommended และ Swagger 2/OpenAPI 3.x รวม 3.2 QUERY และ custom operations, selected refs, security, examples และ discriminator ตรวจละเอียดถึง 4,096 operations ตรวจ webhook ตั้งแต่ OpenAPI 3.1 และตรวจ operationId ซ้ำข้าม paths กับ webhooks ภายใต้เพดานรวมเดียวกัน [runner.rs:849](../native/runner.rs#L849) · [runner.rs:875](../native/runner.rs#L875) · [transfer.rs:1764](../native/transfer.rs#L1764)

- **แก้ในแอป** — ตรวจรายละเอียดถึง 4,096 operations และแจ้งเกินเพดานแทนการหยุดตรวจที่ 1,000 [runner.rs:895](../native/runner.rs#L895)

- **ต้องตรวจต่อ** — lint ไม่ตรวจ schema ครบทุกกฎ ทวน dialect, composition, ref siblings, cycles, external JSON bytes, servers/auth, style/explode, JSON suffix, multipart, mixed order, Cancel และ stale callback
- **หลักฐาน** — [transfer.rs:1634](../native/transfer.rs#L1634) · [transfer.rs:1684](../native/transfer.rs#L1684) · [transfer.rs:2870](../native/transfer.rs#L2870) · [transfer.rs:3679](../native/transfer.rs#L3679) · [references.rs:9](../native/references.rs#L9) · [runner.rs:786](../native/runner.rs#L786) · [main.rs:4219](../native/main.rs#L4219) · [README.md:267](../README.md#L267)

**[11.4](0-index.md#L74) · พบโค้ด** — มี SOAP 1.1/1.2 แบบ document/literal และ RPC/encoded พร้อม XSD, include/redefine, ตัวอย่าง array และข้อจำกัด 32 assets, 100 requests, 256 KiB ต่อตัวอย่าง, รวม 1 MiB

- **ต้องตรวจต่อ** — ตรวจ scalar/struct/rectangular/nested, sequence/choice/all/group/repetition, encoding ที่ปฏิเสธและ cycles ต้องเทียบ XML และ bytes หลัง Send → portable export → additive import → reopen → Send ด้วยคำสั่งผู้ใช้
- **หลักฐาน** — [wsdl.rs:12](../native/wsdl.rs#L12) · [wsdl.rs:713](../native/wsdl.rs#L713) · [wsdl.rs:902](../native/wsdl.rs#L902) · [wsdl.rs:1168](../native/wsdl.rs#L1168) · [wsdl.rs:2011](../native/wsdl.rs#L2011) · [git.rs:573](../native/git.rs#L573)

<a id="section-12"></a>

### 12 · Collection Runner และ isolation

**[12.1](0-index.md#L78) · ปรับโค้ด** — เลือกชุดและลำดับ 1–100 รอบ สูงสุด 1,000 sends รวม callback เมื่อมี tests ใช้ HTTP engine ร่วม มีผลแต่ละ step/iteration, history, assertions, timers, overlay และ broker สำหรับ sendRequest

- **แก้ในแอป** — จองจำนวนครั้งสำหรับขั้นตอนหลักก่อน แล้วให้ callback ที่อนุญาตใช้โควตาที่เหลือจาก 1,000 ครั้ง [runner.rs:525](../native/runner.rs#L525) · [runner.rs:1054](../native/runner.rs#L1054)

- **ต้องตรวจต่อ** — ตรวจสิทธิ์ callback, ความต่าง auth/redirect และ session inputs เทียบ Send, step ที่ล้มเหลวหลัง 100, partial run, Cancel และ cleanup รวมผลจากชุดก่อนหน้าต้องไม่รั่ว
- **หลักฐาน** — [runner.rs:403](../native/runner.rs#L403) · [runner.rs:488](../native/runner.rs#L488) · [runner.rs:550](../native/runner.rs#L550) · [runner.rs:654](../native/runner.rs#L654) · [runner.rs:1120](../native/runner.rs#L1120) · [main.rs:1200](../native/main.rs#L1200) · [README.md:295](../README.md#L295)

**[12.2](0-index.md#L79) · พบโค้ด** — ตรวจ Bun 1.4.4 ผ่าน AppContainer มี admission สูงสุด 4, JobMemoryLimit 128 MiB, CPU 5 วินาที, wall 20 วินาที และ cleanup แยก 5 วินาที

- **ต้องตรวจต่อ** — ตัวเลขในโค้ดเป็นค่ากำหนด ต้องวัด peak ของ job จริงและช่วงเวลาถึง terminal หลัง CPU loop, timer, file/network ที่ค้าง, detached cleanup และยืนยันไม่มีสิทธิ์ส่งต่อหลัง retire
- **หลักฐาน** — [runner_script.js:22](../native/runner_script.js#L22) · [sandbox.rs:559](../native/sandbox.rs#L559) · [sandbox.rs:998](../native/sandbox.rs#L998) · [sandbox.rs:1082](../native/sandbox.rs#L1082) · [sandbox.rs:1144](../native/sandbox.rs#L1144) · [sandbox.rs:1285](../native/sandbox.rs#L1285)

**[12.3](0-index.md#L80) · รอหลักฐาน** — มี Load test/Load hook และคำสั่งรันแยก มี job guard ป้องกันงานซ้อนและตรวจ busy ก่อนปิด

- **ต้องตรวจต่อ** — ยังต้องมีลำดับเหตุการณ์ที่พิสูจน์ explicit execution, duplicate click, ปิดระหว่าง sendRequest แล้วเปิดใหม่ด้วย state ตรงเดิม ไม่มี worker ค้างหรือ replay
- **หลักฐาน** — [runner.rs:22](../native/runner.rs#L22) · [runner.rs:943](../native/runner.rs#L943) · [main.rs:2295](../native/main.rs#L2295) · [main.rs:4842](../native/main.rs#L4842) · [main.rs:4862](../native/main.rs#L4862) · [main.rs:5316](../native/main.rs#L5316)

<a id="section-13"></a>

### 13 · Git workspace

**[13.1](0-index.md#L84) · ปรับโค้ด** — เลือกโฟลเดอร์ repo, init/clone, status/diff, stage/commit, branches, checkout/remote checkout, fetch/pull/push, merge/conflicts และ Review/Apply มี Cancel และระบุ remote ได้

- **แก้ในแอป** — เพิ่ม Remotes เพื่อดูชื่อที่เลือกใช้ได้จาก repo โดยไม่เปิดเผย URL และใช้กฎชื่อเดียวกับ fetch, pull และ push [git_ops.rs:180](../native/git_ops.rs#L180) · [git_ops.rs:2334](../native/git_ops.rs#L2334)

- **ต้องตรวจต่อ** — จำกัด HTTPS ที่ URL ไม่ฝัง credentials หรือ local path, pull แบบ fast-forward และ conflict เฉพาะ portable file ตรวจ credential helper, refspec, remote ที่เลือกและ Cancel กับ Git จริง
- **หลักฐาน** — [main.rs:58](../native/main.rs#L58) · [main.rs:4856](../native/main.rs#L4856) · [git.rs:133](../native/git.rs#L133) · [git_remote.rs:15](../native/git_remote.rs#L15) · [git_ops.rs:163](../native/git_ops.rs#L163) · [git_ops.rs:246](../native/git_ops.rs#L246) · [git_ops.rs:749](../native/git_ops.rs#L749) · [git_ops.rs:871](../native/git_ops.rs#L871) · [git_ops.rs:2442](../native/git_ops.rs#L2442) · [README.md:315](../README.md#L315)

**[13.2](0-index.md#L85) · รอหลักฐาน** — ตรวจ symbolic HEAD เทียบกับ ref ในเครื่อง ถ้าเป็นสาขาปัจจุบันจะล้าง review ค้างและไม่ทำ checkout หรือเขียน journal มี snapshot และ recovery สำหรับการเปลี่ยนแปลงจริง

- **ต้องตรวจต่อ** — ตรวจ detached HEAD, สอง branch ที่ commit เดียวกัน, drain ของ writer ทุกชนิด, dirty workspace, stale review, Cancel ก่อนและหลัง mutation, partial failure, conflict และข้อมูลลับในไฟล์
- **หลักฐาน** — [git.rs:257](../native/git.rs#L257) · [git_ops.rs:358](../native/git_ops.rs#L358) · [git_ops.rs:548](../native/git_ops.rs#L548) · [git_ops.rs:1285](../native/git_ops.rs#L1285) · [git_ops.rs:1472](../native/git_ops.rs#L1472) · [git_ops.rs:1881](../native/git_ops.rs#L1881)

<a id="section-14"></a>

### 14 · Windows integration และการตรวจรับ release

**[14.1](0-index.md#L89) · พบโค้ด** — มี native menu/accelerators, dialogs, OLE drop, clipboard, Open/Save, URL ยืนยันก่อนเปิด, About และการเก็บ geometry, zoom, monitor, maximized

- **ต้องตรวจต่อ** — ยังไม่ยืนยัน dialog Cancel/held reply, path/scheme ผิด, clipboard failure, จอหลุด, minimized/offscreen, DPI และปิดผ่าน Windows ด้วย profile แยก เลื่อนการรันจริงตามข้อ 2
- **หลักฐาน** — [window_menu.rs:57](../native/window_menu.rs#L57) · [file_drop.rs:89](../native/file_drop.rs#L89) · [files.rs:242](../native/files.rs#L242) · [clipboard.rs:24](../native/clipboard.rs#L24) · [main.rs:2720](../native/main.rs#L2720) · [main.rs:2767](../native/main.rs#L2767) · [display_placement.rs:151](../native/display_placement.rs#L151) · [main.rs:5316](../native/main.rs#L5316)

**[14.2](0-index.md#L90) · พักตรวจ** — มี Windows CI สำหรับ locked fetch, vendor และตรวจซ้ำ, offline build และ staging มี Rust verifier เปรียบเทียบ inventory กับ archive ตาม lockfile

- **ต้องตรวจต่อ** — พัก ZIP/checksum และ notices ตามข้อ 1 และ 3 ยังต้องมีหลักฐาน clean restore, tamper refusal, ความทำซ้ำได้, patch provenance และภาระ source จาก bytes จริง
- **หลักฐาน** — [.github/workflows/windows.yml:43](../.github/workflows/windows.yml#L43) · [.github/workflows/windows.yml:63](../.github/workflows/windows.yml#L63) · [tools/src/verify.rs:370](../tools/src/verify.rs#L370) · [tools/src/verify.rs:421](../tools/src/verify.rs#L421)

**[14.3](0-index.md#L91) · รอหลักฐาน** — CI กำหนดเริ่มโปรไฟล์ว่างและมีข้อมูล ตรวจ UI Automation และปิดโปรแกรม พบตัวอย่าง local peers และ UI scripts ใต้ target ซึ่งถูก ignore

- **ต้องตรวจต่อ** — ไม่พบชุดผลผูกกับ snapshot นี้ที่ครอบคลุม wire, UI, persistence, isolation, keyboard, resize, theme และ cleanup ของ profile/port/process การมี script ยังไม่พิสูจน์ผล
- **หลักฐาน** — [.github/workflows/windows.yml:80](../.github/workflows/windows.yml#L80) · [.github/workflows/windows.yml:141](../.github/workflows/windows.yml#L141) · [.gitignore:1](../.gitignore#L1)

**[14.4](0-index.md#L92) · รอหลักฐาน** — มีเกณฑ์ปิดงานในแผนและขั้น archive ใน CI แต่ checkout ที่ตรวจยังมีไฟล์นอก Git index

- **ต้องตรวจต่อ** — ต้องผูก feature parity และ migration parity กับ source/build เดียวกัน มี platform, workflow, fixture, ขอบเขต, ผลจริงและ cleanup ครบ ห้ามรวมผลคนละรุ่นเป็นการผ่าน
- **หลักฐาน** — [.github/workflows/windows.yml:154](../.github/workflows/windows.yml#L154) · [CLAUDE.md:3](../CLAUDE.md#L3)
