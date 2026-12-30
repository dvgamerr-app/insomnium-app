# Insomnium development workflow

## Owner scope: Windows only

- Owner decision (2026-11-19): develop and deliver the application for Windows only. Do not develop, build, package, test or release Linux or macOS versions.
- Linux/macOS requirements and acceptance gates in older plans, CI configuration and historical evidence are outside the current scope; they must not block Windows work or completion. Retain existing files and evidence unless their removal is explicitly requested.
- Keep Windows functionality, security, sandbox, resource limits and legal requirements. If built-in scripts require JavaScript, preserve Windows AppContainer isolation and the owner's runtime constraints.
- Owner decision (2026-11-20): support built-in application features only. Third-party plugin inventories and compatibility APIs without a built-in caller are outside the current scope and must not block migration.
- Owner manages Windows installers. Skip installer creation and VM/install/upgrade/uninstall/signing qualification; these are not prerequisites for continuing or completing the agent's code migration. Preserve existing installer artifacts.

## Native application

- Read docs/0-index.md for ordered requirements and README.md for the implemented workflows.
- Cargo.toml and native/main.rs define the Windows application. Keep UI in GPUI, transport and local storage in Rust.
- Preserve local-first behavior, stable identities, inert imports, bounded work, cancellation and reviewed recovery. Keep secrets out of source control.
- Build with cargo build --locked and check formatting with cargo fmt --all --check.
- Follow applicable ancestor and nested instructions.

Claude coordinates the existing loop, approvals, integration and topic commits. Delegate only useful scoped work:

| Agent              | Deliverable                                          |
| ------------------ | ---------------------------------------------------- |
| insomnium-scout    | Evidence-backed gap, affected files and bounded plan |
| insomnium-builder  | Minimal implementation in exclusively assigned files |
| insomnium-verifier | Acceptance criteria mapped to actual check results   |
| insomnium-reviewer | Independent actionable findings on a supplied diff   |

Each dispatch includes: objective; owned paths (builder) or investigation scope; acceptance criteria; source/diff identity; relevant knowledge/evidence paths; existing dirty files; allowed checks and exclusive resource ownership when needed. Supply the reviewer a diff artifact or diff text; it has no shell. Do not assume workers inherit the conversation.

Parallelize independent reads; serialize overlapping edits and native/profile-mutating checks. Workers return concise results and do not stage, commit, revert, publish or delegate. Missing inputs go back to the coordinator; do not repeatedly ask the user for routine implementation decisions.

The coordinator resolves findings, rechecks after material changes, and commits only verified topic work. Preserve unrelated edits. Use existing Claude resume/compaction and repository handoffs; these prompts are not a new runtime, durable checkpoint engine or OS sandbox. If /compact is unavailable, say so and provide the handoff.

## Owner constraint: local Bun is 1.4.4 and must not be downgraded

- Do not run `bun upgrade --version 1.4.2` or otherwise downgrade the installed Bun; owner rejected it (context: [Node.js Brotli RCE, CVE-2026-111497](https://www.sysdig.com/blog/node2shell-cve-2026-111497-detecting-the-node-js-brotli-rce)).


## Owner rule: finish a topic before documenting it

- Test phase is open (owner-directed): check, build and test runs are allowed. Write tests one feature per file, never duplicate or overlap an existing scenario, and do not restore test files the owner deleted. Do not recreate placeholder fixtures.
- Before downloading, adding a dependency, or writing custom tooling, inventory the runtime APIs, standard library and installed dependencies already available. Use the existing capability when it satisfies the task; for JSONC parsing in Bun scripts, check [Bun.JSONC.parse](https://bun.com/reference/bun/JSONC) before introducing or modifying a parser.
- Owner correction: conserve the user's usage budget. One work item must deliver a complete user workflow with explicit acceptance criteria. A passing isolated case is evidence, not a new deliverable.
- Keep the chosen defect/workflow active until implementation and its required verification finish. Do not switch to easy passing scenarios while the known defect remains unresolved; switch only for a concrete external blocker or owner steering.
- Read instructions once per unchanged scope. Read only relevant source/evidence afterward; do not reload whole plans, histories or instruction files on every continuation.
- Every investigation step must resolve an implementation decision. If repeated investigation produces no new decision or evidence, change the approach instead of adding more probes or summaries.
- Before a test/build, name the changed behavior or unresolved acceptance criterion it proves. Reuse valid evidence; batch affected verification after a coherent implementation. Do not rerun merely to refresh receipts or edit receipt wording.
- Report the delivered behavior, remaining work and next concrete action briefly. Do not present closed-category ratios as overall completion, repeat old blocker paragraphs in unrelated updates, or create a new progress ledger.
- A user pause remains in force. Workflow/document corrections during a pause do not authorize resuming migration, builds or tests.
- ข้อห้ามจากเจ้าของ: ห้ามเขียน Current ซ้ำ ๆ ห้ามจดทุกความคิดหรือทุกขั้นตอนจนเอกสารยาวหลายพันบรรทัด ห้ามสร้าง testcase ซ้ำซาก ให้ทำงานตามแผนจนจบเป็นเรื่อง ๆ ตรวจเฉพาะที่จำเป็น แล้วอัปเดตสรุปสั้น ๆ ครั้งเดียว
- Focus on completing the agreed plan. Do not create redundant test cases, duplicate scenarios or repeatedly rerun passing checks without a relevant change, failure or unresolved concern. Reuse the existing scenario for the same behavior and run only verification needed for the topic.
- Complete implementation and relevant verification for one coherent topic, then update its documentation once with a concise summary: final behavior, evidence, remaining gates and any live handles.
- Never turn STATUS, PLAN or topic documents into a running diary of thoughts, commands, intermediate fixes or repeated “Current”/“follow-up” checkpoints. Replace superseded summaries instead of appending another version; keep detailed execution logs in artifacts.
- Owner clarification: the rejected diary exceeded 3,000 lines, not 300. Never repeat that pattern: finish the topic first, then write one short final summary. Do not transcribe each thought or incremental action into project documents.
- Commit verified work by topic. Do not create a separate documentation/handoff commit after every small code change. Consolidate related code and its final summary before starting the next topic.
- If interrupted, leave only the minimal accurate resume state. Do not duplicate history or claim unfinished work passed.
