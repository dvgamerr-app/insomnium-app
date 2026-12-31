# Insomnium Windows · รายการปรับ UX และ UI

เอกสารสำหรับไล่แก้หน้าจอ GPUI ตามลำดับงานของผู้ใช้ เริ่มจากการเลือกปลายทาง ส่ง request และตรวจผล ก่อนขยายไปยังการจัดการข้อมูลและการทำงานเป็นทีม

**ขอบเขต** มี 10 tool ตาม [navigation.rs](../native/navigation.rs#L8) และ Request Editor อีกหนึ่งพื้นที่หลัก ตารางด้านล่างแยก Response Viewer เป็นหมวดของตัวเองเพราะใช้ร่วมกับ History จึงมี 12 หมวดผลิตภัณฑ์ รวมถึงแถบและเมนูส่วนกลางในหมวด 00 รายการในแต่ละหมวดรวมแท็บ โหมด แผงย่อย และกล่องโต้ตอบตามที่ระบุ

**สถานะงาน** แก้และตรวจตามขอบเขตด้านท้ายแล้ว 73/73 ข้อ (67 ข้อเดิมและ 6 ข้อในหมวด 13) เรียงงานจาก P1 → P2 → P3 เครื่องหมาย [x] ระบุว่าแก้โค้ดแล้วและตรวจตามหลักฐานของหมวดนั้น ส่วน “ตรวจ” ท้ายแต่ละข้อยังเก็บไว้เป็นกรณีทดสอบเพิ่มเติม เลขบรรทัดและข้อความก่อนลูกศรอ้างถึง [โค้ดก่อนแก้](../native/) ตำแหน่งอาจเลื่อนในรุ่นปัจจุบัน

- **P1** ลดโอกาสใช้ผิดปลายทาง ลบข้อมูลผิดขอบเขต หรือกดคำสั่งที่มีผลภายนอกผิด
- **P2** ทำให้งานประจำเข้าใจง่ายและเข้าถึงด้วยคีย์บอร์ด
- **P3** ปรับความสม่ำเสมอและรายละเอียด
- **ลำดับแนะนำ** เริ่ม A03, W01, M02, Q01, T01, H02 และ G03 ก่อน ทั้งหมดเกี่ยวกับการรู้ว่ากำลังทำอะไรกับข้อมูลชุดไหน

## แนวทางจัดหน้าร่วมกัน

มี 73 ข้อ แบ่งเป็น P1 จำนวน 29 ข้อ P2 จำนวน 40 ข้อ และ P3 จำนวน 4 ข้อ ระดับเหล่านี้จัดตามผลกระทบที่คาดหากใช้งานผิด ไม่ใช่จำนวนบั๊กที่ทดสอบพบ

| พื้นที่ | ลำดับที่แนะนำเมื่อปรับ UI |
|---|---|
| หน้าเครื่องมือ เช่น Workspace, Import, Settings | ชื่อหน้าและขอบเขต → ฟอร์มหรือรายการ → ผลตรวจที่แก้ได้ตรงช่อง → ปุ่มหลัก ใช้ระยะขอบเดียวกับ `tool_views.rs:8` และระยะระหว่างกลุ่มมากกว่าระหว่าง label กับช่องกรอก |
| แถบ Request และ Response | วางคำสั่งที่ใช้บ่อยให้เห็นตลอด ใช้เส้นใต้สำหรับแท็บที่เลือก แยกคำสั่งรองในเมนูที่เปิดด้วยคีย์บอร์ดได้ อย่าให้การเปิดตัวกรองดันแท็บจนสลับกลับไม่ได้ |
| รายการ เช่น History, Environment, Runner | ชื่อและสถานะอยู่บรรทัดแรก ขอบเขต เวลา หรือเส้นทางอยู่บรรทัดรอง จัดตัวเลขชิดขวาเมื่อเปรียบเทียบหลายแถว ให้คอลัมน์ชื่อยอมย่อก่อนปุ่มแก้ไข |
| กล่องยืนยันและเมนูซ้อน | หัวข้อระบุการกระทำกับเป้าหมาย เนื้อหาบอกผล ปุ่มยืนยันใช้กริยาจริง เช่น Clear request history ปุ่มยกเลิกอยู่ใกล้กันและ Esc ปิดชั้นบนสุดก่อน |

### สีและสถานะที่วัดจากโค้ด

อัตราส่วนความสว่างสัมพัทธ์ของสีทึบใน `theme.rs:33` คำนวณจากค่า sRGB โดยตรง ไม่รวม opacity, เส้นขอบ หรือการเรนเดอร์ตัวอักษร

| คู่สี | Dark | Light | Nocturne |
|---|---:|---:|---:|
| selected เทียบ sidebar | 1.38:1 | 1.12:1 | 1.45:1 |
| hover เทียบ sidebar | 1.20:1 | 1.09:1 | 1.20:1 |
| focus เทียบ sidebar | 8.98:1 | 6.22:1 | 10.07:1 |
| muted เทียบ sidebar | 8.35:1 | 5.67:1 | 8.43:1 |
| ตัวอักษรขาวเทียบ primary | 6.13:1 | 7.19:1 | 6.13:1 |

ใน Light พื้นหลัง hover และ selected ต่างจาก sidebar เพียงเล็กน้อย จึงควรเริ่ม A06 ด้วยเครื่องหมายถูกหรือเส้นข้างแถวที่เลือก และเก็บกรอบ focus ไว้สำหรับตำแหน่งคีย์บอร์ด เช่น เมื่อเลือกแถวแรกแล้ว Tab ไปปุ่มของแถวสอง ผู้ใช้ควรยังบอกได้ว่าแถวใดถูกเลือก

## 00 · โครงแอปและการนำทาง

**Home และ Workspace (เพิ่มเติมจาก 67 ข้อ)**

- [x] P1 · Set up Git สลับจาก Local และล้าง Undo หลัง Git สำเร็จ ตรวจทั้งสำเร็จ ล้มเหลว และขอปิดระหว่างทำงาน ไฟล์ที่เตรียมไว้ในโฟลเดอร์ปลายทางยังคงอยู่เมื่อไม่สำเร็จ
- [x] P1 · ถ้า startup.yaml เสียระหว่างเปิดแอป ให้เตือนก่อนและปิดซ้ำได้โดยไม่เขียนทับไฟล์เดิม การตรวจงานที่ยังไม่บันทึกยังทำงานแยกกัน
- [x] P1 · แยกแบบฟอร์ม Clone กับ Set up Git ตรวจ URL ผู้ให้บริการและบัญชีก่อนใช้ ตรวจสลับแท็บจาก GitLab ไป Git URL แล้วกลับมาโดยไม่ลงชื่อเข้าใช้จริง
- [x] P2 · อัปเดตแถว Home และปิดเมนูเก่าหลังโหลด YAML หรือไฟล์จาก Git ใหม่ ตรวจแก้ YAML สองครั้งระหว่างกรองด้วยคำค้นเดิม
- [x] P2 · เปิด workspace.yaml หรือ collection.yaml ที่ระบุได้เมื่อโหลดโปรไฟล์เดิมไม่สำเร็จ ตรวจทั้ง collection ภายในและภายนอก workspace โดยไฟล์โปรไฟล์เดิมยังเหมือนเดิม
- [x] P2 · Recent และ Pinned เก็บ HTTP method เต็มสำหรับค้นหา ย่อเฉพาะป้าย ตรวจ REPORT2, X_CUSTOM และค่าที่ไม่ถูกต้อง

- [x] เปิดครั้งแรกมีทางลัดสร้าง request, import, สร้าง collection, เปิด workspace และ clone จาก Git ตรวจวาง cURL แล้วเปิดหน้าตรวจสอบก่อนนำเข้าโดยไม่ส่ง request
- [x] แยก Recent กับ Pinned กรองตามชื่อ method ประเภทหรือ workspace ได้ ตรวจชื่อยาวและรายการ WebSocket ในหน้าต่างแคบ สลับ workspace และเปิด request เดิมจาก Home แล้วยังเห็นผลตอบกลับในแท็บเดิม
- [x] ตรวจ Home ซ้ำบน Windows ด้วยข้อมูลจำลอง 2,300 รายการ ค้นหาแถวสุดท้ายได้ ข้าม Index เสียและสำรองไฟล์ก่อนสร้างใหม่ เปิด Home แล้วเวลาใช้งานเดิมไม่เปลี่ยน และ Pin/Unpin ยังเก็บคำค้นพร้อมคำนวณ Recent ใหม่ไม่เกิน 100 รายการต่อ workspace
- [x] ตรวจการเปิดข้าม workspace เมื่อ request ถูกลบให้ล้างแถวเก่าและอยู่ที่เดิม เมื่อเปิดได้ให้จำแท็บหลังเริ่มแอปใหม่ เปิด collection.yaml ภายนอกผ่าน Local workspace โดยไม่แก้ workspace.yaml เดิม
- [x] ปิดแท็บสุดท้ายแล้วแสดงชื่อ workspace กับปุ่มเริ่มงาน ตรวจการจำขนาด sidebar หลังเปิดใหม่ ตัวเลือกเริ่มแอปทั้งสามแบบ และเปิด collection.yaml โดยตรงเมื่อตั้งให้เริ่มที่ Home

- [x] **P1** เชื่อม Git จาก Local workspace สองครั้งคนละโฟลเดอร์ กลับ Local ได้ทั้งสองครั้ง เปิดโปรเจกต์แรกซ้ำได้ เมื่อโปรไฟล์เก่าทั้งสองตำแหน่งผูกกับ Git อยู่ ยังเปิด Collection ภายนอกได้ และบันทึก request แรกหลังเปิด Local ว่างซ้ำได้โดยไม่ทับโปรไฟล์เดิม
- [x] **P2** แสดงส่วนท้ายพาธแยกชื่อซ้ำใน Home, Recent, Pinned, เมนูสลับ และ Manage workspaces ทดสอบกรองด้วยส่วนท้ายพาธ
- [x] **P2** เปิด collection.yaml และ workspace.yaml โดยตรงได้เมื่อ startup.yaml เสีย โดยเก็บไฟล์ตั้งค่าเดิมไว้
- [x] **P2** เลือกโฟลเดอร์ Collection และ Workspace จาก Open folder บน Home ผ่านหน้าต่าง Windows โดยไฟล์ workspace.yaml เดิมไม่เปลี่ยน

- [x] **P1** เปิด Set up Git จาก Home แล้วตรวจชื่อ workspace ที่ใช้อยู่ใหม่ แถว Local ต้องเปิดกลับไปที่ Local และไม่ให้ปักหมุดลงโปรเจกต์ Git
- [x] **P1** ลาก sidebar ตอน startup.yaml เสียแล้วไฟล์เดิมยังอยู่ เลือก On startup ใน Settings แล้วตรวจสำเนาเดิมก่อนใช้การตั้งค่าใหม่
- [x] **P2** กรอกสามพาธใน New collection, New workspace และ Set up Git สลับแท็บ ปิด Git แล้วสร้าง Collection กับ Workspace ลงคนละโฟลเดอร์โดยไม่เขียนลงพาธ Git

- [x] **A01 P2 · Title bar / Insomnium menu / Search** `chrome.rs:117` `palette.rs:364` — ช่อง Search อยู่ใกล้ Workspace และ Environment ขณะที่ sidebar มีช่องค้นหา request อีกแห่ง → ระบุ “Search commands” และ Ctrl+K เมื่อพื้นที่พอ คงชื่อเต็มใน tooltip เมื่อแคบ · ตรวจค้นชื่อซ้ำข้าม collection ด้วย ↑ ↓ และ Enter แล้วกด Esc กลับช่องเดิมได้
- [x] **A02 P2 · Tabs / Tab list / Rename** `tabs.rs:306` `tabs.rs:420` `controls.rs:586` — ชื่อแท็บยาวถูกตัด → ในรายการแท็บแสดง collection หรือ folder ใต้ชื่อเมื่อซ้ำ ให้ปุ่มปิดมีชื่อเป้าหมาย · ตรวจเปิดสอง request ชื่อเดียวกัน สลับ เปลี่ยนชื่อ และปิดด้วย Ctrl+W โดยไม่เสียร่างอีกแท็บ
- [x] **A03 P1 · Workspace switch / Environment switch** `chrome.rs:284` `navigation.rs:338` — ตัวสลับอยู่แถบบนร่วมกับเครื่องมืออื่น → แสดงชื่อที่เลือกและเครื่องหมายเลือกเสมอ ให้ชื่อเต็มเมื่อโฟกัส · ตรวจสลับ collection ที่มี environment ชื่อเหมือนกัน แล้วอ่านขอบเขตได้ก่อนกด Send
- [x] **A04 P2 · Splitter / Layout** `main.rs:5548` `main.rs:5784` `main.rs:6288` `accessibility.rs:706` — ที่ความกว้างต่ำกว่า 970 เปลี่ยนเป็นบนล่าง เส้นลากหนา 3 px → เพิ่มพื้นที่รับเมาส์รอบเส้นโดยคงเส้นบาง แสดง focus ชัด · ตรวจ 969 และ 970 ที่สัดส่วน 30/50/70 ลาก ปรับด้วยคีย์บอร์ด และดับเบิลคลิกคืนค่าได้
- [x] **A05 P2 · Status / Cancel / Console** `main.rs:6581` — ข้อความสถานะท้ายหน้าต่างถูกตัดบรรทัดเดียว → ให้เปิดอ่านข้อความเต็มที่ผ่านการปิดบังแล้วได้จากจุดเดิม ให้ข้อผิดพลาดของฟอร์มอยู่ข้างช่องด้วย · ตรวจข้อความยาวไม่เบียด Cancel และเปิด Console ได้
- [x] **A06 P2 · Controls / Focus** `controls.rs:359` `accessibility.rs:872` `theme.rs:33` — selected, hover และ focus ใช้สีร่วมทั้งแอป → ใช้เส้นโฟกัสและเครื่องหมายเลือกคนละรูปแบบ คงชื่อปุ่มไอคอนใน UI Automation · ตรวจ Tab และ Shift+Tab แยกปุ่มที่เลือกอยู่จากปุ่มที่พร้อมรับ Enter ได้ทั้งสามธีม

## 01 · Workspace

- [x] **W01 P1 · Recent workspaces** `collection_ui.rs:1237` — ค้นด้วยชื่อหรือพาธได้ แต่แถวแสดงชื่อกับ branch หรือ Local → เพิ่มส่วนท้ายพาธเมื่อชื่อซ้ำและข้อความเมื่อค้นไม่พบ · ตรวจค้นโฟลเดอร์ชื่อเดียวกันสองตำแหน่ง เลือกถูกก่อนเปิด และล้างคำค้นได้
- [x] **W02 P2 · New workspace / Open folder** `collection_ui.rs:1269` `collection_ui.rs:1326` — สร้างใหม่มีชื่อ โฟลเดอร์ และ Initialize Git ส่วนเปิดเดิมเรียกตัวเลือกโฟลเดอร์ → แยกกลุ่ม “สร้างใหม่” กับ “เปิดที่มีอยู่” ให้เห็นปลายทางก่อนสร้าง · ตรวจยกเลิก Browse แล้วชื่อที่กรอกและ workspace เดิมคงอยู่
- [x] **W03 P1 · Open from Git / Connect workspace** `collection_ui.rs:1361` `collection_ui.rs:1418` — การคัดลอก YAML ออกกับการนำ repository เข้ามีฟอร์มคล้ายกัน → แสดงต้นทาง → ปลายทางและทิศทางการคัดลอกเหนือปุ่มหลัก ปิดบังข้อมูลบัญชี · ตรวจ local, URL, provider และโฟลเดอร์ไม่ว่าง โดยไม่ต้องเชื่อม remote จริง
- [x] **W04 P2 · Workspace settings / Workspace Git** `main.rs:5902` `source_control.rs:244` — การตั้งค่า workspace เปิดส่วน Git → ใส่ชื่อ workspace ในหัวเรื่องและระบุทางกลับ Workspaces แยกจาก Settings ของแอป · ตรวจทั้งยังไม่ตั้งค่าและเชื่อมแล้ว

## 02 · Collections และแถบด้านข้าง

แถว API สูง 1.9 rem คอลัมน์ป้ายหน้าชื่อกว้าง 2.3 rem แสดงสูงสุด 4 ตัวอักษร เช่น GET, QRY, POST, PTCH, DEL, OPT, WS, GQL, SSE หรือ gRPC ส่วน Custom ใช้ 4 ตัวแรก ชื่อยาวแสดง `...` รหัสสถานะอยู่ขวาสุด วางเมาส์เพื่อดูชื่อเต็มและ Type พร้อม Method ภาพ 90–95

- [x] **C01 P2 · Collections / Search requests / Filter** `sidebar.rs:31` `tree_ui.rs:417` — ตัวกรองและเมนูสร้างอยู่ในพื้นที่เดียวกับโครงต้นไม้ → แสดงขอบเขตค้นหาและทางล้างตัวกรอง แยก “ยังไม่มี request” จาก “ไม่พบผลลัพธ์” · ตรวจกรองเฉพาะ collection แล้วคืนโครงพับเดิม
- [x] **C02 P2 · New collection / Open folder / Import** `collection_ui.rs:1546` `tree_ui.rs:419` — ช่อง Empty destination folder ปล่อยว่างได้เมื่อสร้างใต้ workspace → แสดงตำแหน่งที่จะสร้างตามค่าจริงใต้ช่อง และแยก Open folder ออกจาก Create · ตรวจเว้นว่าง เลือกโฟลเดอร์เอง และพบชื่อชน
- [x] **C03 P1 · Folder และ Request actions** `tree_ui.rs:432` `tree_ui.rs:52` — New request, New folder, Rename, Duplicate, Move, Move up/down และ Delete อยู่ในเมนูตามบริบท → แบ่งกลุ่มสร้าง ย้าย และลบ แสดงชื่อกับ parent ในการยืนยัน · ตรวจยกเลิกแล้ว selection เดิมยังอยู่ และไม่แก้ชื่อซ้ำอีกกิ่ง
- [x] **C04 P1 · Reload from disk / Restore backup / Export** `tree_ui.rs:423` `tree_ui.rs:444` `collection_ui.rs:576` — คำสั่งอ่านกลับและส่งออกอยู่คนละเมนู → ระบุแหล่งข้อมูล ขอบเขต และผลต่อร่างก่อนยืนยัน · ตรวจด้วยสำเนาทดสอบว่า Cancel ไม่เปลี่ยนข้อมูล

## 03 · Manage collection

**Collection Editor** เปิดจากชื่อใน Sidebar ส่วนลูกศรใช้พับรายการ เริ่มที่ Variables และจำส่วนที่เปิดไว้เมื่อกลับมาแท็บเดิม โฟลเดอร์มีเฉพาะ Variables และ Settings

ตรวจบน Windows ด้วยข้อมูลจำลองที่ 960×700 และ 776×609 ทดสอบเพิ่มตัวแปรจากตาราง ดูแหล่งที่มาของค่า กู้ค่าหลังกรอก Bulk Edit ผิดรูปแบบ และเปิดไฟล์ตรวจค่าที่บันทึก เซิร์ฟเวอร์ในเครื่องได้รับ Bearer token จากตัวแปรและ Cookie ตามที่ตั้งไว้ ลบ Cookie หนึ่งรายการแล้วยังเห็นอีกรายการ

- [x] **M01 P3 · Settings** `collection_ui.rs` — มีจำนวน Requests และ Collection folder → จัดเป็นคู่ชื่อกับค่า ให้พาธยาวตัดบรรทัดได้ · ตรวจทั้งแบบมีและไม่มีโฟลเดอร์
- [x] **M02 P1 · Authentication** `collection_auth.rs:593` `collection_auth.rs:636` — credential ใช้ร่วมทุก environment ภายใต้ origin ที่บันทึก → วางชื่อ collection, origin และขอบเขตไว้ติดปุ่มบันทึก ระบุผลเมื่อแทนค่าของเดิม · ตรวจ Bearer Token, Authorization header และ OAuth 2.0 โดยไม่มี secret ในคำสรุป
- [x] **M03 P2 · Variables** `collection_variables.rs` — ชื่อ scope อยู่เหนือช่องข้อความและปุ่ม Save ใช้ชื่อกลาง → ระบุ collection หรือ folder พร้อมตัวอย่าง key=value และสถานะหลังบันทึก · ตรวจตัวแปรชื่อเดียวกันต่างระดับและบรรทัดผิดรูปแบบ
- [x] **M04 P1 · Cookies** `cookie_view.rs` — Set cookie, Cookies, Remove cookie, Clear cookies และการจำคุกกี้อยู่แถวเดียวกัน → แยกคำสั่งล้างจากการแก้รายตัว แสดง host และขอบเขตของแต่ละคำสั่งโดยไม่แสดงค่า cookie · ตรวจ session only, remember, ไม่มี request และยกเลิกการล้าง

## 04 · Request Editor

### การส่งและการตั้งค่า

- [x] **Q01 P1 · Protocol / Method / URL / Send options** `main.rs:5930` — HTTP แสดงเฉพาะ Method หน้า URL เลือกจากรายการหรือ Custom… แล้วกด Apply หรือ Enter เปลี่ยนโปรโตคอลที่ Change type ส่วน WebSocket และ gRPC เปิดรายการชนิดโดยตรง · มี 8 Method โดย QUERY อยู่ถัดจาก GET ใช้ป้าย QRY สีฟ้าอมเขียวใน Collections และ History ทดสอบ 7 Method เดิมและ 5 ชนิดในภาพ 90–97 และตรวจ QUERY กับเซิร์ฟเวอร์จำลองทั้งพารามิเตอร์และ JSON Body ในภาพ 100–110 รวมถึงทดสอบ OpenAPI → cURL → QUERY ผ่าน
- [x] **Q02 P2 · Request options / Pin** `main.rs:5855` `main.rs:5917` — ชื่อ โฟลเดอร์ Move to collection, Up/Down, Duplicate, Open URL และ Delete อยู่ในแผงเดียว Pin ปรากฏเมื่อ hover หรือ focus → แบ่งกลุ่มข้อมูล ตำแหน่ง และคำสั่งเสี่ยง ให้เห็นสถานะปักหมุดเมื่อเมาส์ออก · ตรวจเลื่อนถึงท้ายแผงและ Esc กลับปุ่มเปิด
- [x] **Q03 P2 · Params / Headers / Rows / Bulk edit** `request_view.rs:30` `request_view.rs:151` — การเลือกแถวเปลี่ยน Add row เป็น Replace row และเพิ่ม Disable, Earlier, Later, Remove row → เน้นแถวที่กำลังแก้และวาง Cancel คู่กับ Replace · ตรวจ Extract query, คีย์ซ้ำ, ค่าว่าง, แถวปิดใช้ และสลับ Bulk โดยไม่เปลี่ยนลำดับ · WebSocket และ SSE ใช้ Params แบบแถวและ Bulk edit ร่วมกับ HTTP และ GraphQL ตรวจผ่านเซิร์ฟเวอร์จำลองว่าพารามิเตอร์สองบรรทัดไปถึงเป็น page=1&limit=20
- [x] **Q04 P1 · Headers → Authorization** `request_view.rs:40` `collection_auth.rs:716` — Inherit from collection และ No Auth มีผลต่อค่าที่บันทึก → แสดงแหล่ง Auth ที่ใช้งานกับผลการเปลี่ยนติดตัวเลือก และแยก Apply จาก Send · ตรวจ Authorization header, OAuth 2.0, .netrc และกรณี Signing ควบคุม header
- [x] **Q05 P2 · Body / Body type selector** `navigation.rs:4` `main.rs:5950` — แถบชนิดข้อมูล Insert tag, Attach และ Format ใช้ความสูงคงที่ → ให้ตัวเลือกที่ใช้ได้กับโหมดปัจจุบันมาก่อน ย้ายส่วนเกินไปเมนูเมื่อแคบ บอกผลก่อนใช้ไฟล์แทนเนื้อหา · ตรวจ Text, JSON, XML, Form URL Encoded, Multipart, Binary และ None รวมไฟล์แนบหลายชิ้น
- [x] **Q06 P1 · Signing / Request network** `main.rs:5868` `main.rs:5952` `main.rs:5997` — Signing เปิดจากแถบแท็บ ส่วน Request network อยู่ใน Request options ทั้งคู่ใช้ key=value → แสดงชื่อ request และป้าย Session only คงคำเตือนเรื่อง redirect ใกล้ Signing · ตรวจแยกออกจากค่าเริ่มต้น Network และไม่แสดงคีย์ลับใน error · Exact Headers ตรวจค่ารวมหลังรับค่า Session และมีปุ่มใช้ HTTP/1.1 ปิด Proxy และ Redirect เฉพาะคำขอนี้เมื่อแก้ได้ครบ
- [x] **Q07 P2 · Scripts / Request chaining / Assertions** `main.rs:6008` `script_guide.rs:137` — mapping, Imported scripts, Examples, Help, Run script และ Run with response เรียงตามแนวตั้ง → แยกหัวข้อส่งค่าต่อกับทดสอบ ระบุว่าใช้ response ใดก่อนรันและเชื่อมผลกับ Test Results · ตรวจเปิดตัวอย่างแล้วปิดได้โดยไม่เขียนทับร่างหรือรันเอง

### Insert template tag และการเติมคำ

- [x] **T01 P1 · ตำแหน่งแทรก** `request_view.rs:30` `main.rs:5923` — ตัวแก้แบบแถวใช้ field 47 ร่วมกันจึงแสดงเพียง Value → แสดง Params / Headers / Body และชื่อคีย์ที่กำลังแก้ถ้ามี ห้ามใส่ค่าจริงลงหัวเรื่อง · ตรวจ URL, Body, Headers, Params, Authorization, WebSocket, gRPC และแถวใหม่ที่ยังไม่มีชื่อ
- [x] **T02 P2 · ค้นหาและเลือก** `main.rs:176` `main.rs:5934` `main.rs:6321` — Enter เลือกผลแรกของหน้าปัจจุบัน แต่คำใบ้ปรากฏเฉพาะหน้าเดียว เครื่องหมายถูกบอกตัวที่เลือกไปแล้ว → แยกแถวที่ Enter จะเลือกออกจากรายการที่เลือกไว้ และคงคำใบ้เมื่อมีหลายหน้า · ตรวจ 0, 1, 50, 51 รายการ เปลี่ยนคำค้นจากหน้าสอง และกด Enter หลังเลื่อน
- [x] **T03 P2 · Expression / Insert tag / Cancel** `main.rs:2396` `main.rs:5943` `controls.rs:394` — ช่องเดียวรองรับ expression ปกติและ legacy tag → เพิ่มตัวอย่างรูปแบบที่จะใส่โดยไม่ resolve ค่าจริง แจ้งผิดรูปแบบใกล้ช่อง · ตรวจ Enter แทรกครั้งเดียว, Esc คืน focus, เปลี่ยนแท็บหรือแหล่งข้อมูลแล้วไม่เขียนผิดปลายทาง
- [x] **T04 P2 · Autocomplete เมื่อพิมพ์ `{{`** `output_completion.rs:207` `output_completion.rs:300` — ใช้รายการและการจับคีย์แยกจากตัวเลือกแบบเต็ม → แสดงแถวปัจจุบันและคำใบ้ตามคีย์ที่รองรับจริง · ตรวจ ↑ ↓, Enter และ Esc โดยไม่เปิดตัวแก้ Expression ซ้อน

### หน้าตามโปรโตคอล

- [x] **P01 P2 · GraphQL** `main.rs:5998` `main.rs:6036` — Schema, Schema + metadata, Operations, Query, Variables และการเติมคำใช้พื้นที่เดียวกัน → จัด Load/Forget schema และเครื่องมือ Go to type, Describe, Complete, Generate, Use example ไว้กลุ่มรอง แยก Lint, Apply และ Send raw query ให้ชัด · ตรวจไม่มี schema หลาย operation และ query ผิด
- [x] **P02 P1 · WebSocket** `main.rs:5978` — Message, Saved messages และ Initial text อยู่ใกล้กัน ปุ่มส่งชื่อ Text, JSON, Binary, Ping → ระบุข้อความที่จะส่งตอนเชื่อมกับข้อความที่จะส่งทันที แยก Close WS จากปุ่มส่ง · ตรวจ Store, Recall, Duplicate, Update, Remove, Import และ Export ไม่ส่งเอง
- [x] **P03 P2 · SSE / Live transcript** `main.rs:6180` — Pause view และ Follow ควบคุมการเลื่อน ส่วน Cancel หยุดงาน → แสดง “ยังรับข้อมูลอยู่” เมื่อหยุดติดตามและแยกสถานะจบการเชื่อมต่อ · ตรวจเปิด History ระหว่าง stream และกลับมาดูข้อมูลล่าสุด
- [x] **P04 P1 · gRPC** `main.rs:5990` `main.rs:6023` — แหล่ง Proto และ ProtoJSON / Legacy Long อยู่ Params ส่วน Live gRPC, Live + history, Message, Commit และ EOF อยู่ Body → สรุป schema กับโหมดปัจจุบันเหนือข้อความ แยก EOF จาก Commit · ตรวจ reflection, Proto folder, Include folder, List/Move/Remove/Clear sources และ Apply sources ก่อนเปิด stream

## 05 · Response Viewer

- [x] **V01 P2 · JSON / Body / Raw** `request_view.rs:180` — แท็บแรกเปลี่ยนชื่อตามข้อมูล ส่วน Raw อยู่ถัดกัน → คงตำแหน่งแท็บและระบุชนิดเนื้อหากับสถานะว่าเป็นข้อมูลปัจจุบันหรือ History ใกล้หัวข้อ · ตรวจ JSON object, array, text, binary และยังไม่ได้ส่ง
- [x] **V02 P2 · Headers / Table / View text** `request_view.rs:257` `request_view.rs:344` — สลับตารางกับข้อความได้ ค่าในตารางถูกตัด → ให้ดูค่าที่ยาวผ่าน View text ได้โดยคงกฎปิดบังข้อมูล แยกปุ่มคัดลอกทั้งชุดออกจากเมนูรายค่า · ตรวจ header ซ้ำ ค่าว่าง และไม่มี header
- [x] **V03 P2 · Test Results / Cookies / Timeline** `request_view.rs:212` `main.rs:5286` — Test Results ขึ้นกับหน้าที่เปิด ส่วน Cookies กับ Timeline อยู่ถัดกัน → แยกข้อความ “ยังไม่ได้รันทดสอบ” “ไม่มี cookie” และ “ไม่มีข้อมูลเวลา” ให้ต่างจากส่งล้มเหลว · ตรวจสลับกลับจาก History และกรณีเชื่อมต่อไม่สำเร็จ
- [x] **V04 P2 · Response options / Filter / Format / Sent / Media** `main.rs:6131` `main.rs:6165` — มีทั้งตัวกรองและเครื่องมือแสดงข้อมูลที่ขึ้นกับชนิด response → แสดงสถานะกรองเมื่อตัวเลือกปิดและทางคืนข้อมูลเต็ม ใส่เลขหน้าคู่ PDF back/next · ตรวจภาพ PDF หลายหน้า Play/Stop audio และ transcript
- [x] **V05 P1 · Copy / Download / Save as variable** `request_view.rs:270` `output_menu.rs:264` — Copy อาจเป็น Base64 และการบันทึกตัวแปรเขียนกฎไป Scripts → ระบุรูปแบบและขอบเขตที่จะคัดลอก ให้แยก Copy value, Copy JSONPath หรือ header name กับการแทนตัวแปร · ตรวจชื่อชน Cancel และ Replace ด้วยข้อมูลจำลอง

## 06 · Environment

- [x] **E01 P1 · Collection / Environment list** `environment_view.rs:548` `environment_view.rs:587` `environment_view.rs:813` — รายการค้นหา Base, New environment, Remove environment และชื่อ Active environment อยู่คนละส่วน → แสดงคู่ collection กับ environment ติดหัวตารางและในคำยืนยัน · ตรวจชื่อซ้ำต่าง collection, ค้นไม่พบ และกลับ Base
- [x] **E02 P2 · Table Editor / Add / Edit** `environment_view.rs:675` `environment_view.rs:771` — คอลัมน์ Status กว้าง 44 px ส่วน Key และ Value ถูกตัด → จัดพื้นที่ตามข้อความและปุ่มจริง ให้สถานะเปิดใช้กับ Public/Private อ่านแยกกันได้ · ตรวจแก้ชื่อยาว เลื่อนหน้า และ Cancel edit โดยไม่เผยค่าลับ
- [x] **E03 P1 · Bulk Edit** `environment_view.rs:880` — Environment overrides, Global variables และ Private variables แยกเป็นช่องในแผงเดียว → ระบุขอบเขตใกล้แต่ละช่องและให้เห็นชัดเมื่อกำลังแสดง private · ตรวจ Show/Hide, เปลี่ยน environment และกลับ Table Editor โดยไม่ย้ายค่าข้าม scope
- [x] **E04 P1 · Session inputs** `environment_view.rs:941` `main.rs:2436` — Bind prompt, Read OS, OS info, Bind cookie, Text file และ Clear inputs อยู่กลุ่มเดียว → แยก “อ่านข้อมูล” ออกจาก “ล้าง” บอกปลายทางกับอายุข้อมูลก่อนอนุญาต · ตรวจปฏิเสธแล้วไม่มีค่าผูกใหม่และไม่มีข้อมูลจริงใน Console

## 07 · Import / Spec

เลือก Requests, Environment, HAR, WebSocket, Spec หรือ Tests แล้วเปิดไฟล์หรือวางข้อมูล ช่องต้นฉบับใช้ร่วมกันทุกหมวด กด Supporting files เมื่อจำเป็น ก่อนเพิ่ม request ให้ตรวจปลายทางใน Review import การออกจากหน้ารีวิวจะยกเลิกการยืนยันเดิม

- [x] **I01 P2 · Open / Add refs / cURL files / Postman files / HAR + history** `tool_views.rs:180` — ปุ่มเลือกแหล่งและไฟล์ประกอบนำหน้าช่องวางข้อมูล → แยกแถว “เลือกหรือวางข้อมูล” กับ “เพิ่มไฟล์ประกอบ” ระบุว่า HAR จะนำ history มาด้วย · ตรวจวางข้อความ เปิดไฟล์ ขาดไฟล์อ้างอิง และยกเลิก
- [x] **I02 P1 · Import / Import env / Import messages** `tool_views.rs:207` `environment_import.rs:519` — ปลายทางต่างชนิดใช้พื้นที่เดียวกันและ Import messages ขึ้นเฉพาะ WebSocket → สรุปชนิด จำนวน และปลายทางก่อนยืนยัน · ตรวจข้อมูลนำเข้าไม่ส่ง request หรือรัน script เอง
- [x] **I03 P1 · Import environment review** `environment_import.rs:535` `environment_import.rs:513` — เลือก Keep existing values หรือ Update all และขยาย View changes ได้ → วางจำนวนค่าที่เปลี่ยนไว้ติดปุ่มยืนยัน แสดงนโยบายทุกหน้าและทาง Undo เมื่อใช้ได้ · ตรวจ Base, ชื่อชน, เปลี่ยนชื่อ, หน้าถัดไป และค่าที่ปิดบัง
- [x] **I04 P2 · Specification / Test picker** `tool_views.rs:220` — Format spec, Recommended / Structural, Lint, List tests, Load test และ Export YAML อยู่บริเวณเดียว → แยกตรวจคุณภาพจากส่งออก ระบุชุดกฎที่เลือกและตำแหน่งข้อผิดพลาด · ตรวจไฟล์ไม่มี tests, มีหลาย tests และ YAML ผิดรูปแบบ

## 08 · Runner

เปิดด้วย Ctrl+K → Runner หรือจากเมนู collection เอาปุ่มเปิดที่ท้ายแถบแท็บออกแล้ว

- [x] **R01 P2 · Functional / Collection / Scope** `runner_ui.rs:121` `runner_picker.rs:77` — เลือกและเรียง HTTP/GraphQL ได้ → วางจำนวนที่เลือกกับลำดับการรันไว้ใกล้ Iterations คงปุ่มย้ายด้วยคีย์บอร์ดคู่กับ drag · ตรวจ All collections, ไม่มีรายการ, ย้ายข้ามตำแหน่ง และ Clear all
- [x] **R02 P1 · Performance** `runner_ui.rs:215` `runner_ui.rs:415` — มี preset, Custom, Virtual users และ Runs per user → สรุปจำนวนครั้งส่งจากแผนจริง พร้อมขอบเขตและโหมดก่อนยืนยัน · ตรวจเปลี่ยนจาก Functional แล้วจำนวนอัปเดต ยกเลิกโดยไม่สร้าง traffic
- [x] **R03 P2 · CSV data (Test data) / Advanced settings** `runner_ui.rs:257` `runner_ui.rs:324` — ชื่อไฟล์ถูกตัด และ Expected HTTP status อยู่ในส่วนขยาย → ระบุไฟล์ที่ใช้ จำนวนแถว และค่าที่เปลี่ยนจากค่าเริ่มต้นในสรุป · ตรวจ CSV template, Choose/Remove CSV, ข้อมูลผิด และ Status only
- [x] **R04 P1 · Running / Results / Failed only / Passed / Text** `runner_results.rs:136` `runner_results.rs:291` — Stop, Run again, Run failed และ Retry มีผลคนละขอบเขต → แยกปุ่มส่งซ้ำทั้งชุดกับรายตัว แสดงจำนวนที่จะส่งและคงคำเตือนเมื่อการตั้งค่าเปลี่ยน · ตรวจ stopped, failed, passed และช่วง finalizing
- [x] **R05 P2 · Result details / Export report** `runner_results.rs:421` `runner_results.rs:571` — ขยายแต่ละขั้นเพื่อดู Request, Response, Test script → ให้ชื่อขั้นและรอบอยู่เหนือรายละเอียด คงตัวกรองเมื่อยุบและระบุขอบเขตตอน export · ตรวจคำขอชื่อซ้ำหลายรอบและขั้นที่ไม่มี response
- [x] **R06 P2 · Recent runs / Last results / Edit run** `runner_ui.rs:36` `runner_ui.rs:115` — รายการเก่าและผลล่าสุดเปิดแยกจากฟอร์ม → แสดงเวลาและโหมดในหัวรายงาน แยก Back กับ Edit run · ตรวจไม่มีประวัติ เปิดรายงานเก่าแล้วกลับได้โดยไม่เริ่มรันใหม่

## 09 · History

History ที่ด้านล่าง Collections จะเปลี่ยนแถบซ้ายเป็นรายการประวัติ เลือกแถวเพื่อดู response เต็มแท็บ กด Collections เพื่อกลับไปยังรายการ request

- [x] **H01 P2 · All requests / This request / Load older** `tool_views.rs:60` — ปุ่มเดียวแสดงขอบเขตปัจจุบัน ชื่อแถวยาวอยู่ในรายการที่ซ่อนส่วนล้นแนวนอน → ใช้ตัวเลือกสองสถานะและแสดงชื่อ request ที่กรอง คงเวลา environment และระยะเวลาที่อ่านได้ · ตรวจสลับขอบเขต โหลดเพิ่ม และเปิด Historical Response Viewer
- [x] **H02 P1 · Clear request history / Clear all history** `tool_views.rs:118` `main.rs:4530` — มีคำเตือนในขั้นยืนยันแล้ว แต่แถวปุ่มยังไม่บอกผลต่อทุก environment หรือรายงาน Runner → เพิ่มคำอธิบายก่อนกด แยกปุ่มล้างจาก Load older · ตรวจทั้งสองขอบเขตและยกเลิกโดยจำนวนรายการไม่เปลี่ยน

## 10 · Console

- [x] **L01 P2 · Session Console** `tool_views.rs:160` — ข้อความล่าสุดอยู่บนสุดและทุกบรรทัดใช้รูปแบบเดียวกัน → ระบุลำดับในหัวข้อ แยกแต่ละเหตุการณ์ด้วยช่องไฟและตัวบอกประเภทเมื่อมีข้อมูล คงข้อความปลอดภัยเดิม · ตรวจ No messages yet, ข้อความซ้ำ, ข้อผิดพลาดยาว และการอ่านโดยไม่ใช้สี

## 11 · Sync Changes / Workspace Git

- [x] **Set up Git และเมนู Git ในแถบล่าง** เปิดจากหน้า Request เดิม ใช้ Git ในเครื่องหรือเชื่อมกับทีม ส่วน Clone อยู่ใน Home และ Workspaces ตรวจด้วย repository จำลองว่า Connect ไม่ Push เอง เลือกปลายทาง `staging` แล้ว Commit & Push ไปเฉพาะ branch นั้น เปิด Diff และ History ได้ รวมถึงปิดเมนูด้วย Esc หรือคลิกด้านนอกที่ขนาด 780×610 ส่วนการลงชื่อเข้าใช้ GitHub และ GitLab ด้วยบัญชีจริงยังไม่ได้ทดสอบ

- [x] **G01 P1 · Your changes / Ready to share / Team changes** `source_control.rs:306` `source_control.rs:406` — ปุ่มหลักเปลี่ยนระหว่าง Save version กับ Sync now → วาง branch และทิศทางรับส่งใกล้ปุ่ม แยกบันทึกในเครื่องจากส่งให้ทีม · ตรวจ offline, checking, ไม่มีการเปลี่ยนแปลง และมีทั้งขาเข้าและออก
- [x] **G02 P2 · Repository / Branch / Account / Advanced** `source_control.rs:274` `source_control.rs:551` — Create branch, Set remote, Change account, Git commands อยู่หลายระดับ → แสดง repository, branch และบัญชีแบบปิดบังในสรุป พร้อมทางกลับจาก Advanced · ตรวจ local, HTTPS, ไม่มีบัญชี และ reconnect โดยไม่เผย token
- [x] **G03 P1 · Conflict resolution** `sync_diff.rs:438` `sync_diff.rs:526` — เลือกเวอร์ชันทีละส่วนและดูผลก่อนใช้ได้ → ระบุ Yours กับ Team พร้อมชื่อไฟล์และจำนวนที่ยังไม่ตัดสินใจ แยกการลบไฟล์จากค่าว่าง · ตรวจกรณีขัดแย้งหลายช่อง เปลี่ยนตัวเลือกและยกเลิกโดยไม่เขียนไฟล์จริง
- [x] **G04 P2 · Diff tabs** `api_diff.rs:4` `sync_diff.rs:269` `sync_diff.rs:663` — Overview, Query, Headers, Body, Tests และ YAML แสดงตามชนิด diff โดย preview มีขีดจำกัด → วางทางไป YAML ติดคำเตือนเมื่อแสดงไม่ครบ และคงตัวบอกเพิ่ม/ลบนอกเหนือจากสี · ตรวจไม่มีการเปลี่ยนในหมวด, เกิน 200 ตำแหน่ง และเนื้อหายาว

## 12 · Settings

- [x] **S01 P2 · Layout** `appearance.rs` — ย้ายสัดส่วน Request และ Response มาไว้ที่ Appearance ใช้ค่าร่วมกับตัวแบ่งในหน้า Request และคืนค่าเริ่มต้นได้
- [x] **S02 P2 · Appearance** `appearance.rs` — แสดงตัวอย่างธีม สีเน้น 11 สี Zoom ขนาดตัวอักษรพร้อมตัวอย่าง JSON และข้อมูลตัวเรนเดอร์ การสลับ GPU/CPU ต้องใช้บิลด์ที่รองรับและเปิดแอปใหม่
- [x] **S03 P2 · Network** `settings_view.rs` `request_network.rs` — แก้ค่า Session ใน HTTP, Proxy, TLS & Certificates แล้วกด Apply ร่วมกัน ช่อง Timeout ใช้วินาที ส่วน Advanced ใช้มิลลิวินาที ฝั่ง Request แยก Inherited และ Custom · ตรวจค่า Advanced ก่อน Apply ถ้าค่าผิดจะคงค่าเดิมไว้ เมื่อยังมี draft ให้ Apply หรือ Discard ก่อนเปลี่ยน Local เป็น Git workspace
- [x] **S04 P1 · Certificates** `settings_view.rs` — เลือกไฟล์ CA และ CRL หรือวางพาธเอง ตรวจช่วง TLS และระบุขอบเขต host กับ port ของ client certificate
- [x] **S05 P1 · Proxy** `settings_view.rs` — เลือก System, Direct หรือ Custom แสดงช่อง URL เฉพาะ Custom ลบรายการ Bypass ทีละตัวได้ · ลบรายการสุดท้ายจะกำหนด no_proxy ว่าง ส่วน Reset ลบคีย์เพื่อกลับไปใช้ค่าระบบ ตรวจทั้งสองแบบใน Advanced บน Windows
- [x] **S06 P1 · Data & Storage** `storage_settings.rs` — เปิดโฟลเดอร์หรือคัดลอกพาธโปรไฟล์ แสดงวันเวลา Backup และตรวจข้อมูลก่อนยืนยันกู้คืน
- [x] **S07 P3 · Shortcuts** `settings_view.rs` — ค้นหาจากชื่อคำสั่งหรือคีย์ลัด รวมถึงวิธีแทรก Template Tag
- [x] **S08 P3 · About** `settings_view.rs` — แสดงเวอร์ชันและข้อความ License ครบ

## 13 · ส่ง Request และอ่าน Response

- [x] **Q08 P1 · แยกผลเดิมออกจากคำขอที่กำลังแก้** เมื่อเปลี่ยน Type, Method, URL หรือ Params ให้แสดง Previous response พร้อม Method หรือ Type เดิม ซ่อนสถานะเก่าใน Sidebar จนกว่าจะส่งใหม่หรือกลับไปใช้ค่าเดิม
- [x] **Q09 P1 · ตรวจ URL ก่อนส่ง** แท็บ Params นับค่าที่อยู่ใน URL รวมกับแถวที่เปิดใช้ แสดง URL รวมโดยคงตัวแปร template ไว้เพื่อไม่เปิดเผยค่าที่แทนลงไป
- [x] **V06 P2 · ขยายพื้นที่อ่าน** ปุ่ม Expand response ซ่อน Sidebar และช่องแก้คำขอ กด Restore หรือ Esc เพื่อกลับ ถ้าเปิดช่องค้นหาอยู่ Esc ครั้งแรกจะปิดช่องค้นหาก่อน
- [x] **V07 P2 · จัดเครื่องมือ Response** วาง Find และ Filter ด้วยกัน แยก Download และ Copy ด้วยเส้นคั่น วาง Expand ท้ายแถว และเพิ่มคำอธิบายเมื่อชี้ปุ่ม
- [x] **V08 P2 · ค้นหาใน Response** กด Ctrl+F เมื่อโฟกัสที่ Response หรือกดแว่นขยาย ใช้ Enter และ Shift+Enter เพื่อไปผลถัดไปและก่อนหน้า มีลูกศรและตัวนับตำแหน่ง เมื่อแอปตัดตัวอย่างที่ 128 KiB จะค้นหาเฉพาะข้อความที่แสดง
- [x] **V09 P3 · อ่านขนาด Body** แสดง B, KB และ MB ตามฐาน 1,000 สำหรับข้อมูลไบนารีใช้จำนวนไบต์ก่อนแปลงเป็น Base64

## เกณฑ์ตรวจรับร่วมหลังลงมือแก้

| สภาพทดสอบ | สิ่งที่ต้องเห็น |
|---|---|
| 1440×900, 900×700, 760×600 และขอบ 969/970 | แถบหลักไม่ชนกัน เข้าถึงปุ่มท้ายแผงได้ เมนู Method, Body type, Send options และ Request options อยู่ใกล้ปุ่มเปิดแม้ตำแหน่งแถบเปลี่ยน ดู `main.rs:5811` |
| Light / Dark / Nocturne, ซูมแอปและ Windows DPI 100% / 150% | ชื่อยาว ภาษาไทย ตัวเลขและไอคอนไม่ขาด แยก selected, focus, disabled และ error ได้ ย้ายจอแล้วเมนูยังอยู่ในหน้าต่าง |
| เมาส์ คีย์บอร์ด และ Windows Narrator | ชื่อและสถานะตรงกับปุ่มที่เห็น Tab ไม่หลุดไปส่วนที่ถูกบัง Esc คืน focus ปุ่มเปิด ปุ่มไอคอนที่พึ่ง hover ใช้ด้วยคีย์บอร์ดได้ |
| ว่าง กำลังทำงาน ยกเลิก ผิดพลาด สำเร็จ | บอกขั้นต่อไปได้ ร่างไม่หายเมื่อแก้ข้อผิดพลาด กดซ้ำไม่ส่งงานซ้อน ผลไม่ข้ามแท็บหรือ environment |
| ข้อมูลทดสอบ | ใช้ workspace ชั่วคราวกับปลายทางจำลองเท่านั้น ทดสอบชื่อซ้ำและข้อความยาว ตรวจภาพและ log ว่าไม่มี secret ก่อนแนบหลักฐาน |

## หลักฐานและขอบเขตการตรวจ

**Sidebar · C03 / Q02** คลิกขวาหรือกด ⋯ ที่แถวเพื่อเปลี่ยนชื่อ ย้าย ทำสำเนา ตั้งเป็นรายการโปรด หรือลบ กด F2 เพื่อแก้ชื่อ ลากที่จับหรือใช้ Alt+↑ / ↓ เพื่อเรียงลำดับแยกจาก Runner ปุ่ม Undo คืน Request หรือ Folder ว่างที่ลบล่าสุดได้ภายใน 10 วินาที การลบหรือย้าย Request สุดท้ายจะเก็บ Collection ไว้ ตรวจด้วยชุด Workspace และ Storage 4 กรณีและ Windows 9 กรณี ภาพ 130–159 จากโปรไฟล์จำลองครอบคลุมการย้ายข้าม Collection การคืนโฟลเดอร์พร้อมตัวแปร และการเปิดแอปใหม่หลังลบ Request สุดท้าย

รอบปรับ Sidebar, History, Import และ Runner ทดสอบ Windows เฉพาะส่วนที่เกี่ยวข้องผ่าน 6/6 ภาพ 70–80 ครอบคลุมหน้าต่าง 1440×900 และ 776×609 สลับหมวดโดยเก็บต้นฉบับ ตรวจการกลับจาก History ยกเลิกแล้วรีวิวใหม่ และยืนยันเพิ่ม cURL ในโปรไฟล์จำลอง

ใช้โปรไฟล์ชั่วคราวบน Windows กับบริการในเครื่อง ภาพที่อ้างด้วยเลขนำหน้าอยู่ใน `target/tag-check/screens/` ของเครื่องที่ทดสอบ เป็นไฟล์ชั่วคราวและอาจถูกล้างเมื่อทำความสะอาด build ชื่อไฟล์โค้ดในตารางอยู่ใน `native/` และลงท้ายด้วย `.rs`

| รายการ | จุดที่ตรวจ | หลักฐานของหมวด |
|---|---|---|
| A01 A02 A03 A04 A05 A06 | chrome, tabs, controls, accessibility | ภาพ 11, 14, 50 และ 51 ทดสอบตัวแบ่งที่ 30/50/70% ทั้งสองด้านของ 970 px และทดสอบเปลี่ยนชื่อแท็บกับยกเลิกการส่งผ่าน UI Automation |
| W01 W02 W03 W04 | collection_ui, git_ui | ภาพ 28–29, 56–57 แยก first/Orders กับ second/Orders ค้นจนไม่พบและล้างคำค้น ทดสอบสร้างและเปิด workspace ในเครื่องและ Git ซ้ำ |
| C01 C02 C03 C04 | tree_ui, collection_ui | ภาพ 30 ทดสอบค้นใน collection ที่พับอยู่ ยืนยันและยกเลิกลบ โหลดการแก้ไขจากดิสก์ และกู้จากสำเนาทดสอบ |
| M01 M02 M03 M04 | collection_ui, collection_auth | ภาพ 20 ทั้งสี่แท็บ ทดสอบการยืนยันย้าย auth การข้าม auth และข้อความที่แสดงเฉพาะชื่อ cookie |
| Q08 Q09 V06 V07 V08 V09 | main, navigation, request_view, http, controls, code_editor, settings_view | ทดสอบ HTTP และการนำเข้า 8/8 และ Windows 5/5 ภาพ 111–124 ตรวจ QUERY → POST, Params 2, การขยายและคืนพื้นที่, แถบเครื่องมือ และขนาด 88 B, 1.5 KB, 1.25 MB ภาพ 125–127 ตรวจ Ctrl+F และตำแหน่ง 1/5 → 2/5 → 1/5 |
| Q01 Q02 Q03 Q04 Q05 Q06 Q07 | main, request_view, rows | ภาพ 01–03, 08–10, 21–24, 42–43, 51–52 ทดสอบแก้แถว ส่งด้วยค่าระดับ request รัน assertion และเปิด Mode ที่สัดส่วน 30% เพื่อเข้าถึง Attach และ Format |
| T01 T02 T03 T04 | main, output_completion, request_view | ภาพ 01–03, 40–41, 46, 53–55 ทดสอบ Enter เลือกแล้วแทรก ค้นจากหน้าสองจนเหลือหนึ่งรายการ ตรวจ error ช่องว่างและเปลี่ยนแท็บก่อนแทรก ตรวจคีย์ของ autocomplete จากโค้ด |
| P01 P02 P03 P04 | main, grpc | ภาพ 44–49 และชุดทดสอบ GraphQL เปลี่ยน endpoint ระหว่างโหลด, streams และ gRPC |
| V01 V02 V03 V04 V05 | main, output_menu | ภาพ 04–07, 10 ทดสอบการกรอง stream ต้นฉบับสำหรับดาวน์โหลด และนำค่าจาก response ไปใช้ในอีกแท็บ |
| E01 E02 E03 E04 | environment_view, environment_import | ภาพ 25–27 ทดสอบการแยก private values และ request overrides กับการตรวจชื่อซ้ำก่อนนำเข้า |
| I01 I02 I03 I04 | tool_views, references, environment_import | ภาพ 31 และชุด transfer กับ environment import ตรวจข้อมูลชนกันและการนำเข้าสเปก |
| R01 R02 R03 R04 R05 R06 | runner_ui, runner_picker, runner_results, runner_state | ภาพ 34–38 ทดสอบ CSV การหยุดงาน การส่งซ้ำเฉพาะแถวที่ล้มเหลว การยืนยันขอบเขต และบันทึกรายงาน |
| H01 H02 L01 | tool_views, main | ภาพ 32–33, 58 เปิด History เลือก This request แล้วกด Esc ที่กล่องยืนยัน ตรวจคำเตือน All requests จากโค้ด |
| G01 G02 G03 G04 | git_ui, source_control, sync_diff | ทดสอบ repository จำลอง เปลี่ยน branch เปิดใหม่ กู้หลัง offline ตรวจทั้งสองเวอร์ชันและแยกมุมมอง YAML |
| S01 S02 S03 S04 S05 S06 S07 S08 | settings_view | ภาพ 190–208 ตรวจเปิดใหม่โดยไม่กด Save แล้วยังใช้ Light, Zoom 106% และสัดส่วน 55/45 เปิดครบห้าหมวดที่ 1100×780 และทดสอบเมนูย่อที่ 776×609 ค้นหา timeout_ms แล้วแก้เป็น 45.125 วินาที ตรวจค่า Inherited 45125 ms เปลี่ยน HTTP version เฉพาะ Request และคืนค่า ลบ Bypass หนึ่งรายการ ตรวจ Backup แล้วยกเลิก |

- `cargo test --locked --offline --bin insomnium -- --include-ignored --test-threads=1` ผ่าน 104/104 ระหว่างพัฒนา
- `cargo test --locked --test windows -- --ignored --test-threads=1` รอบแรกผ่าน 27/30 แก้การแสดง YAML และชื่อคำสั่งแก้ conflict แล้วรันสองกรณีนี้พร้อมกรณีใช้ค่า response ข้ามแท็บที่หมดเวลา ผ่านทั้ง 3 กรณี
- หลังปรับรอบสุดท้าย ทดสอบ Windows ซ้ำ 5 กรณีเกี่ยวกับ stream, network, tag และ workspace ผ่าน 5/5 ตรวจหน้าต่างขนาดเล็กและเมนูเพิ่มเติมด้วย UI Automation ผ่าน build, `cargo fmt --all --check` และ `git diff --check`
- ยังไม่ได้ทดสอบทุกเงื่อนไขท้ายข้อร่วมกัน โดยเฉพาะ Narrator, DPI 100/150% บนหลายจอจริง, การคืนโฟกัสทุกเมนู, การใช้คีย์บอร์ดเมื่อซูมสูง และการเล่นเสียงหรือเปลี่ยนหน้า PDF ด้วยมือ
