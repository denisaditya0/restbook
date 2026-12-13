# restbook — milestones

The single place to cut a ticket from. `02-ui-plan.md` owns the rules a pane has
to satisfy, `03-backend-plan.md` owns the pipeline and crate boundaries, and
`08-qol-backlog.md` owns the closed record of what used to feel unfinished; this
file owns *what ships when*.

## Status and release lanes

One place to see what ships when. A row is usually several pull requests; a
version bump is still only ever made in the release commit (`docs/10`).

The order follows one question: **does the item create, mutate, or restore a
tab↔collection binding?** Nothing that does may ship before `0.2.0`; everything
that does not is free to land earlier, which is why most of what used to sit in
`0.2.x` now has a `0.1.x` slot. An item moving between lanes must keep that
test, or `0.2.1` stops being the only place bindings change shape.

| Version | Lane | Contents | Done when |
|---|---|---|---|
| `0.1.3` | small fixes | Settings › Updates downloads, verifies and opens the update; one release channel. That pair was planned as `0.1.2` and is the tree `master` already holds; the version was never cut, so it ships here. Then: menu trimmed to its commands (the View rows duplicate the edge toggles); Settings › Storage gets a folder picker instead of the *"add a restbook.json marker to a folder"* instruction; `Tab` accepts in the completion lists (U35); Updates says `GitHub releases` instead of printing the URL; the environment chip stops truncating to `No enviro…` and moves out of the Collections pane into the titlebar, leaving that pane collection-only; the response copy controls move from the header strip into the panel body | A `0.1.1` install upgrades in place from the published installer, `latest.json` points at the tag, and one before/after capture per visible item; no setting row remains an instruction |
| `0.1.4` | response pane, and the canvas made tractable | Find in the body (U56): a query field with match count and next/previous over the pretty rows *and* the raw block; stop parsing every `set-cookie` header on each frame just to size a badge (`panels/response.rs:1013` → store the count with the record); stop cloning the row set every frame (`panels/response.rs:951`). **The workspace toast moves to the kit's notification layer**, deferred from `0.1.3`, which is what puts it above dialogs. **An update offer that does not need Settings**: a launch check that finds a newer release opens a dialog — *Install now* / *Later* / *Skip this version* — reusing `Updates::install`, which already downloads, verifies the `sha256` and hands the package to the OS. A skip is remembered (`settings.json`), so it does not nag. Auto-**install** without a prompt stays out until builds are signed (`10-release-and-updates.md` R4). **Then the test harness, and no split.** `crates/app/src/test_support.rs`: `init_ui` (theme installed, motion reduced) and a `DataDir` guard that points `RESTBOOK_DATA_DIR` at a temporary directory — what makes a full-window test possible, since `Workspace::new` opens the real store otherwise. That is why the dock tests in `workspace/mod.rs` build panes by hand today. Behaviour-neutral for the app | `--preview response` captures; a test that the cookie count is computed once per response, not per frame; no toast can render under an open dialog; an available update offers itself on launch and a skipped version does not; the full suite passing |
| `0.1.5` | the canvas split, whole | `workspace/mod.rs` into five modules — updates, delete/undo, tabs, persistence, dock/flash (`08-qol-backlog.md` 6.5). **One step per pull request**, merged in that order, each behaviour-neutral and with the suite green before the next: a 1,600-line move reviewed in one diff cannot show a relocation from a rewrite. The split is its own release rather than the tail of a feature lane, which is what let it slip inside `0.1.4`. Its worked precedent is Zedis's own `src/root.rs` (1,440 → 946 lines, `docs/agents/refactor-plan.md`). Everything `0.1.5` used to hold — raw editors for `Form` bodies and params, single-cookie edit/delete — moves to `0.1.6` | The full suite passing unchanged across every step, and `impl Workspace` at roughly 900 lines of code at the end; no capture, because nothing visible changes |
| `0.1.6` | request editing, history scoping | Raw editors for a `Form` body and for the params list, over a text↔`Kv` round-trip in `core` (`kv_text`: repeated keys and percent-encoding survive); edit or delete a single cookie. **The right-dock History pane takes over the per-request list**: an *All* / *This request* scope beside its search box, scoped by `Store::history_for_origin` with a URL fallback for a `Standalone` request, and “Earlier sends…” reveals that pane already scoped instead of sliding in `history_sheet.rs`, which is deleted. **Also the redirect credential fix (`B27`)**: a redirect to another host stops carrying `Authorization`, `Cookie`, and `Proxy-Authorization`, and an `https → http` downgrade is refused unless the request is `insecure` | Round-trip tests in `core`; captures of both raw views and of the History pane in both scopes; deleting one cookie leaves the others in place (the jar is not persisted, so a reopen starts a fresh session); picking a row in the pane restores the stored response and no overlay opens; a redirect to another host drops the credential headers |
| `0.1.7` | **files: import and export** | An **Import…** file dialog over `ImportFormat::detect`, landing one new collection per collection the file holds (a HAR can be several) and reporting the `BulkImport.skipped` items with their reasons; an **Export…** picker offering *This collection* (Postman v2.1, HAR, or a one-collection bundle) and *Everything* (bundle only, the one format that carries environments). Import also appears in the empty request state beside *New request*, so a blank window can start from a cURL paste or a file instead of only a new tab | Captures of the import result and the export picker; a two-host HAR yields two collections; a malformed file changes nothing and names the failing item; a one-collection export carries no other collection or environment |
| `0.1.8` | history filters, and failures that name themselves | Method, status, and date-range filters plus per-row delete, over `Store::search_history` gaining filter parameters (`B21`); the *All* / *This request* scope shipped in `0.1.6`. **Failures say what failed.** `transport_error` keeps the `reqwest` cause chain instead of only its wrapper, so a certificate, DNS, or connect problem reads as itself and `restbook.log` carries the same detail; an actual timeout says `timed out`. A failure carries its kind (certificate, timeout, connect) rather than only a sentence, so the response pane can act on it without matching English text. **Every failed send is one issue view**, not a red banner over an empty body: a centred alert icon, a kind-named title (`Certificate not trusted`, `Request timed out`, `Couldn't connect`), one sentence of what happened and the next step, and its actions. The raw engine message and the log sit behind a **Details** disclosure, loaded when opened — so the view stays generic while the specific cause is one click away, instead of the whole technical string always painted across the panel. When the kind is an untrusted certificate, the issue view offers **Disable SSL verification and resend**: a response-pane event, never a direct mutation, so the canvas flips `insecure` on the request and sends again — the same flag the Settings checkbox sets, with its red warning left in place | `B21` tests; a filtered list and a deleted row both survive a reopen; a capture of the filter row. A TLS failure against an untrusted internal chain shows the certificate issue view instead of `error sending request`, and its Details disclose the cause chain; a generic failure shows the same view under its own title; the resend control returns the response with verification off and the request then shows the warning; a real timeout reads as a timeout; no separate status strip or "shown above" placeholder survives a failure; an offline test proves a wrapped cause is preserved and a failure is classified |
| `0.1.9` | **secrets at rest, before anything else** | A patch lane, because principle 1 is not a later milestone: the app can already write secrets in the clear. One pull request each, in this order. **1. File modes.** Every file the app creates — the data directory, the history database, `restbook.log`, `settings.json`, `layout.json`, `restbook.local.json`, and any history JSONL — is created `0600` (directories `0700`) where the platform supports it; nothing sets a mode today. **2. The last two URL leaks.** `workspace/send.rs` prints the resolved URL unredacted on its `sent` and `cancelled` debug lines, while the `info` outcome and the `failed:` line already go through `logging::redact_url`; route those two through it, and strip query and userinfo from a transport error's text before it reaches the log or the Details disclosure, because `reqwest` embeds the URL in it. **3. Say it in the window.** A plaintext fallback (no `sqlcipher`, or a keyring failure) is announced on stderr only, which a GUI user never sees; the status bar carries the mode and the warning beside the storage chip, and `open_store`'s "history stays local" line (`storage.rs:136-139`) stops reading as reassurance for a plaintext file. **4. The workspace history.** `FolderStore` serves history from `.restbook/history.jsonl`, which holds every request and response body and is plaintext "on purpose" (`store/src/folder.rs:95-117`). That is the one shipped path where the headline promise is false, and it is not a feature gate: `FolderStore` hardcodes `JsonlStore` (`folder.rs:98`, `:117`) whether or not `sqlcipher` is compiled, while the per-user path goes through `storage.rs::open_history`, which already opens `SqlcipherStore` and imports a legacy `history.jsonl`. Fix it as a seam: `FolderStore` takes its history as an injected `Arc<dyn Store>` — the store crate must not decide which is in use — and `open_store` calls `open_history(<root>/.restbook)` for a workspace too, with a strict mode that refuses to write history when the keyring is unavailable rather than falling back to plaintext, because a workspace is the tree a user shares | A send in a folder workspace leaves no readable body under `.restbook/`; a file the app created is `0600` on Unix; a `RUST_LOG=debug` run of a request with a token in its query shows no token on any line; a `--no-default-features` build shows the plaintext warning in the status bar; an existing `history.jsonl` is imported once and the plaintext file is removed |
| `0.1.10` | keyboard and scale | A `?` shortcuts sheet built from the binding table; a palette audit test that every `Command` has exactly one row (and every pane keeps its focus and close rows); a generated 3,000-request workspace test asserting the tree stays responsive; a recent-workspaces list and switcher; **long menus scroll** — the history filter, titlebar menu, and collection row menus set `.scrollable(true)`, because `PopupMenu` defaults to clipping at the window edge; **the kit bump** — `gpui-kit` 0.7.3 → 0.11.0 and the matching `gpui-pre` test-support pin, as its own pull request before the `0.2.0` UI moves, so the save dialog is not written against 0.7.3 APIs | The audit test and the scale test pass, with the scale run's timing recorded in the test's comment; the recent list survives a reopen and opens the chosen workspace; the filter menu is still reachable and scrolls at the 640×480 window floor; the 0.11.0 bump leaves the suite green with no feature change |
| `0.1.11` (never cut) | one type scale | The rem helpers and `Metrics` font sizes disagree by 1–2px for the same role (`08-qol-backlog.md` 6.6), so pick one and convert the other. Whole-tree, never per-file | The conversion is one step with a capture per pane; the rem helpers and `Metrics` derive from one source |
| `0.2.0` | **collection and save behaviour** | **Pre-work, one pull request each, suite green at every step**: `panels/collections.rs` loses its tree model to `collections/tree.rs`, and `07-flows.md` grows the behaviour-flow tables this lane changes — the save dialog's destination, the move, and the collection verbs' new POV. The rest of the old structure lane (the `response.rs` split, `preview::Pane` over `PanelName`, `ui/format.rs`, the shared kv/parts row helper) lands just before the lane that consumes it, not here. Then: saving picks its destination (collections and their folders listed, plus *New collection…*) instead of requiring a sidebar selection first, which retires `save_destination()` as a gate and the *"nothing to save into"* flash with it; selection returns to being navigation; a bound tab can be re-bound (move to another collection); create-and-save in one step; the collection filter stops deep-cloning the tree per keystroke (`collections/tree.rs:26`). **Collection verbs move out of the titlebar**: save, import, and export are commands about collections, so they belong on the Collections pane (header and row menus), and the window menu keeps only window-level entries. **Both storage modes are in scope**: a destination is a collection whether it is a database row or a directory under a `restbook.json` workspace | A request can be saved with nothing selected in the sidebar; a saved request can be moved; a 3,000-request tree filters without a visible stall; the titlebar menu lists no collection verb and each is reachable from the Collections pane |
| `0.2.1` | state that depends on it | Persist the open tabs (`layout.json` schema bump, plus a rule for a tab whose bound node was deleted); import *into an existing* collection, reusing the picker the save dialog gained | A restart restores the same tabs and the same active tab; a deleted node drops or demotes its tab by the documented rule |
| `0.2.2` | **one import, and the tree it lands in** | **3.7, B30, U65, in that order, because they are one user story.** Importing Cloudflare's 29 MB OpenAPI document (3,934 requests) froze the window for seconds and left the app near 900 MB resident, slow long after the import had finished. The parser was not the cause: the collection it lands arrives with every folder expanded, so the Collections tree built roughly 6,000 rows on **every repaint**. So the tree is flattened and virtualized — `CollectionsPanel::flatten` yields one row per *visible* node over a cached `Rc<Vec<FlatRow>>`, `uniform_list("collections-rows", …)` paints only the on-screen range, and a collapse toggle bumps the revision the cache is keyed on. An import still lands expanded, as the file is written: what changed is the cost of painting it. The guess stops building a DOM it throws away (`RootKeys`, a visitor over the root map: the 452 ms, +137 MB pass is gone), and the import names its file and step from the pick to the report, cancelling before the parse when the notification is closed. The save/move/import **destination picker** is a searchable, virtualized `Select` rather than a menu that built one view per destination — a large workspace puts thousands of folders behind it — and the import report caps each list at 50 rows and counts the rest. Still open from B30: the read half — deserializing into the shapes the reader needs instead of walking a `Value` — which is one pass already and buys less than the tree did. Everything this lane used to carry — the `Copy as…` menu, the paste confirm, the real find bar, the Headers filter, the **Timings** view, Settings › Network — is **not** in `0.2.2` and waits for a lane that names it | The 29 MB document lands without a stall, the import's own heap peak is ~144 MB rather than ~281 MB, and the tree paints only the rows on screen; collapsing a collection removes its rows from the flattened list; the busy notification names the file and closing it cancels before the parse, with a notice either way; the destination picker filters as you type and lays out only on-screen rows; engine and app suites, both `fmt --check` and both `clippy` runs green; a `--preview collections` capture |
| `0.2.3` | **first run, quit, and layout** | What a new window opens on, plus the empty sidebar, idle response, and no-hit history (X4; the blank request state's import action ships in `0.1.7`). The save-and-quit decision — prompt, always save, or never save — applied to a bound tab as well as a draft, with the answer remembered in Settings (X3). The last of the responsive width rule: a per-region usable minimum enforced by the window floor rather than the split handle, written in `07-flows.md` (X1). **Scroll and minimum-size policy**: every popup that can exceed the window height sets `.scrollable(true)`; every custom scroll region uses the visible `overflow_*_scrollbar` variant rather than the hidden `overflow_*_scroll` one; a pane that cannot shrink scrolls instead of clipping. The rule is written in `05-ui-guide.md` and `07-flows.md` — **done**: the collection and environment switchers scroll (their rows are user data), the request editor, environment, response headers/cookies/failure, and the kv/URL completion lists use `overflow_*_scrollbar`, and the policy is stated in both docs. Two regions keep the hidden variant on purpose: the response body (the wrapper caps its max-content width, which the horizontal-scroll render tests pin) and the request tab strip (the wrapper takes the handle `scroll_to_item` drives). A **side-by-side** center option beside the stacked Request-over-Response, reached from the response header's split toggle and the palette's *Toggle side-by-side* command, persisted in `layout.json` (the dock's split axis) — **done**: `Workspace::toggle_center_orientation`, `CenterOrientation`; this replaces the “center split is fixed” decision in `07-flows.md` | A fresh data directory opens on the chosen screen; quitting with an edited bound tab does what the decision says; a window at the documented minimum (`MIN_WINDOW_WIDTH`, a side-by-side centre with the docks collapsed as the width requires) still reaches Send and every pane, with a min-size capture per pane and a render test at that floor; the flip control changes the split and the choice survives a reopen |
| `0.2.4` | **one command table and keyboard policy** | The palette, the titlebar menu, and `actions::bindings()` derived from one `Command` table, so a command cannot exist in two of the three (X5). The keyboard/focus rules that follow: `F2` renames the selected row, and `F6`/`Shift+F6` cycle pane focus over `PanelName::all` (X6). `Tab` accepting a completion (U35) already shipped in `0.1.3`; this lane only cleans up the docs that still listed it as pending | The `07-flows.md` audit test passes over the derived table; every binding still parses eagerly in its test; a capture per changed screen |
| `0.2.5` | **one `Document` per tab, and a request kept only once it is sent** | A response that lands after a tab switch goes to the tab that sent it, and each tab keeps its own scroll and focus state (X2). Every `Entity<Document>` consumer changes signature, which is why it sits alone in a lane. The migration's independent holes are closed: a fetched OAuth token stays with the tab that asked (`apply_token_result`), a history pick repoints `last_url` so the cookie jar and history scope follow the restored request, an in-progress cookie edit is cleared on a tab change, and the strip marks the one in-flight send with a spinner while the other tabs' Send is disabled with a reason (B3/B4), and quitting cancels the request in flight on whichever tab owns it (A6). A request is now kept only once it is sent: typing or a paste fills a tab in memory, and Send mints the draft row before `prepare`, so a failed send keeps it; every autosave, switch, and quit write is update-only, so an unfiled tab never creates a row or is restored. A paste-cURL or history pick opens its own tab unless the active one is an untouched page and resolves the row's owner, so neither replaces edits or a binding; deleting an open node drops its tab to unfiled. Closing the sending tab cancels its transfer (A4). Recorded as open, in `07-flows.md`: pretty/raw, find, and failure details stay shared across tabs (B5), and the per-tab view maps are never pruned on close (`08-qol-backlog.md` 3.13). It also folds in the security hardening — the import file-size cap and malformed-fixture corpus, the `cargo audit` CI step, the insecure warning outside the Settings tab (U64), and the `SECURITY.md` opt-out. The per-entry body cap (`B21`) is not in this lane: it shipped in `0.3.2` with the rest of the retention work | A late response never paints into another tab; a token fetched for a switched-away tab stays in that tab; the full suite green; each tab restores its own response view, scroll, and editor tab; the strip spinner marks the sending tab and the other tabs' Send is disabled; quitting cancels a send on a background tab; a pick's cookie jar and history scope name the picked request; an insecure request shows its warning in the URL row and on the strip; an over-32 MB import is refused; a malformed corpus errors without panicking; `cargo audit` is clean in CI; an unsent tab creates no draft row and is not restored, while Send on an unfiled tab mints a draft that reopens; a paste or pick opens a new tab rather than replacing a bound one; deleting an open node drops its tab to unfiled; closing the sending tab cancels its transfer |
| `0.2.6` | **collection inheritance, one level** | A collection can carry variables, auth, and default headers that its saved requests inherit — variables resolved between Environment and Request (`B22`), auth as an explicit `Inherit` state the Auth tab shows rather than a silent fallback (`B26`, `U34`), and headers overridden by name. Collection level only: folder scopes and a workspace scope stay out, and the Request tier keeps no producer because `RequestDef` has no field to carry a name. The precedence tier already exists — `vars.rs` orders Global, Collection, Environment, Request, Live and its tests fill Collection — so this lane supplies the **producer**: `variables.rs::resolve_scopes` gains the collection layer, `Variables::scoped` fills it from the active tab's collection, `scoped_names` lists it, and `secret_of` gains the Collection branch or a collection secret prints unmasked. `Collection` gains `variables`, `auth`, and `headers`, all `#[serde(default)]`, carried by both stores, `FolderStore`, and import/export, and `visit_collection_secrets` walks the two new field lists under the collection's own owner id so no redaction plumbing is added. `Auth` gains `Inherit` — a serde-visible addition — while `Auth::None` stays the enum's default, so an existing collection sends exactly what it sent before; a request created inside a collection is created with `Inherit`, and Bruno's `auth: inherit` imports as `Inherit` rather than `None` plus a note, superseding `U62`'s import rule. `prepare` takes the inherited context as an argument so `core` stays pure, and headers merge request rows → collection → `default_headers()`, first wins by case-insensitive name. Editing is a settings disclosure on the selected collection in the Collections pane, so the lane adds no pane and no `PanelName`; the choices are recorded in `07-flows.md` | A request picks up a collection variable and the inspector names Collection as the winning scope; a `secret` collection variable renders masked; a request set to inherit sends the collection's auth and the Auth tab names what it resolves to; a request's own header beats the collection's of the same name, which beats `Accept: */*`; a collection written before the fields existed parses, and a request whose `auth` predates `Inherit` still loads and sends unchanged; a Bruno request with `auth: inherit` imports as inherit; an export carries the collection's variables and auth through the redaction slot list; a row collection and a directory collection both round-trip the fields; a `--preview collections` capture of the disclosure |
| `0.2.7` | **the active tab's path, made cheap** | Behaviour-neutral first, suite green before the next step. One `bind_tab` helper for the request → `Origin` → document → `point_at` tail that `commit_save`, `adopt_saved`, `pick_history`, and `imported` each repeat, because they have already drifted once and this is also where a tab switch reveals its bound row (`08-qol-backlog.md` 3.6: selecting a tab still leaves the sidebar selection where it was). Then the repeated work goes: `persist_tabs` stops re-dumping the dock — a switch, new, close, move, duplicate, reopen, paste, pick, or save re-serializes the whole `Saved { layout, tabs }` on the UI thread when only the tabs changed, so the dock state is dumped where it changes (`schedule_save`) and reused by a tab-only write; `refresh_drafts` stops re-reading every draft and its body through `Store::drafts()` for a write whose row the caller already holds, and upserts or removes that one row on the `Unsaved` list instead; `ResponsePanel::reload_history` leaves the foreground for the background-executor-plus-epoch path `HistoryPanel::reload` already uses, so an encrypted history query cannot stall a paint | A tab switch writes no dock state and a dock drag still does; a send, a save, and a close each update the `Unsaved` list with no `drafts()` read (assert the call count, as the `set-cookie` test asserts the parse count); a tab switch selects its bound row and expands its ancestors; a superseded response-history query cannot paint over a newer one; the suite green at every step; `--preview all` unchanged |
| `0.2.8` | **the files that outgrew themselves** | Behaviour-neutral, one pull request per step, suite green before the next. `panels/response.rs` is 4,091 lines; it splits into `display.rs` (decode, highlight, and find helpers plus the `DisplayCache`), `find.rs`, `cookies.rs`, and `failure.rs`, leaving `mod.rs` the panel and its render — the shape `collections/` already has with `tree.rs`. `panels/collections/mod.rs` is 2,377 lines; its row renderers move to `rows.rs`, leaving the pane, its events, and its store writes. A thin helper for the `BasePanel` + `Panel` + `Focusable` boilerplate every pane repeats is in scope only if it stays a helper: a macro that hides the trait impls is not a win | The suite green through every step and `--preview all` identical before and after, which is the capture that proves a relocation rather than a rewrite; no module under `panels/response/` or `panels/collections/` past ~1,000 lines; no behaviour change |
| `0.3.0` | **history storage efficiency and visibility** | **Pre-work, one pull request each, suite green at every step**: split `store/src/sqlcipher.rs` — schema, history, collections, drafts, and the codec share one ~1,900-line file — into `schema.rs`, `history.rs`, `collections.rs`, and `drafts.rs`, so the migration below is a reviewable change rather than a rewrite in place. Then: keep the same history in less space, still encrypted, and make the stored size visible. Store response bodies as a BLOB instead of `body_b64` (removing the 33% base64 expansion) and compress each body with zstd behind a `body_codec` flag; existing rows stay readable and a mixed database decodes both encodings. `Store::history_stats()` reports the database bytes, execution count, and the largest stored response, shown read-only in Settings › Storage. The History pane's row gains the stored response size beside the status and age; `HistoryHit` carries it, so the list does not fetch the whole entry. **No history-size or retention cap is added here**: this is about the same history taking less space, not keeping less of it; the retention pass and the per-entry body cap are `0.3.2` | The file split lands behaviour-neutral, suite green, before the codec migration; a mixed database written before and after the migration serves both; the BLOB path removes the base64 expansion; a compressed body round-trips byte-for-byte; the same history is materially smaller; a history row shows its size and an entry stored before the field existed reads as unknown rather than zero; Settings › Storage shows the size and count |
| `0.3.1` | **Settings opens without closing the window** | A patch cut after `0.3.0` shipped, because opening Settings closed the window: the Storage page's history totals were read by upgrading the workspace's weak entity inside `Workspace`'s own update, a re-entrant borrow that panicked. `open_settings` now reads `self.store.history_stats()` on `&self` and passes the result into the dialog, so the builder never re-enters the workspace. The regression test builds the real `base::Root`, because `open_dialog` needs the component window state it installs | Opening Settings from any pane paints the dialog and leaves the window alive; the Storage totals still show; `workspace::tests::settings_dialog::opening_settings_does_not_reenter_the_workspace` passes |
| `0.3.2` | **encrypted local secrets, and consent-based history retention** | The tracked half already ships placeholders: `FolderStore::save_collection` and `save_environment` redact through `core::secrets`, and export does the same. What is left is the local half — `restbook.local.json` holds the real values, globals, drafts, and the spliced-back secrets in the clear. Encrypt those values under the keyring key, and for a teammate who needs a value from a clone, add the out-of-band workspace key that encrypts a shared value in the tracked file and still refuses to reveal it without the key. Folds in the two competitor behaviours that match principle 3: a row whose value cannot be decrypted is reported and named rather than dropped (Insomnia #10755, #10756), and a write flushes before it is reported as done (Yaak #686). Then the rest of `B21`, batched here so `0.3.x` stays few releases: retention never deletes silently — `Store::history_retention` forecasts the rows past the count and age limits, the History pane offers a confirm, and one switch turns both off — plus the per-entry body cap with its truncation flag, FTS5 over the response body, and keyset pagination | A clone without the key shows a placeholder; with it, the value resolves; no readable secret remains in `restbook.local.json`; a value that fails to decrypt is named in the report and never overwritten; an export reports success only after the file is flushed; nothing trims on launch or on send, only a confirmed pass; a stored body over the cap is truncated and marked; a search matches body text; paging past the first page returns stable rows across a write |
| `0.3.3` | **engine features: response reuse, Digest auth, and the auth-code flow** | `{{chain:login.token}}` plus the *From response…* picker (moved from `0.3.2`), with the transport sending the source request first when no response exists; `Digest` joins `Auth`, which stopped at none, inherit, basic, bearer, API key, and OAuth 2.0 while both reference clients ship it (Yaak #667); `NTLM` is deferred, because its handshake has to finish on one pinned connection (`B34`); and the loopback listener that completes OAuth's authorization-code flow (`B20`) | A value picked from another response resolves and sends; a Digest request answers a 401 challenge; the browser flow completes against loopback; the full suite green |
| `0.3.4` | **one file per request, and the import/streaming queue** | **Done**: each request is its own file under `collections/<slug>/requests/`, `collection.json` keeps the settings and the folder tree with an id-only stub per request, an existing workspace is migrated on open (marker format 2), and a newer marker is refused. **Done, behaviour-neutral**: `folder.rs` split the way `0.3.0` split `sqlcipher.rs` — the store in `folder/mod.rs`, the on-disk shapes and their IO in `folder/layout.rs`, the local half in `folder/local.rs`, the tests in `folder/tests.rs`. **Done**: re-importing an OpenAPI document into an existing collection — `openapi::reimport` matches an operation by method and path, fills only what a request lacks, and the review dialog shows the change set and writes nothing until Update. **Done**: schema composition (the Bruno axis: #9639, #9664, #9701, #9702, #9613, #9826, #9533) — a body's schema is read the way 3.1/3.2 describe it, with `$ref`s followed (inside `allOf` too), `oneOf`/`anyOf` taking its first variant, `type` lists read as their first non-null kind, and a self-referring schema stopping at `{}`. Then the remaining engine queue, in this order: **Done**: batch import of several files or a directory in one pick (Yaak #706), and the `.bru`, Insomnia, and Postman-environment importers; then `B24`'s external-change detection, which is also Yaak's "report, never clobber" (#725); streamed bodies to disk with `U57` and streamed uploads (`B23`); and `B30`'s read half | Both reference clients diff one request, not a whole collection; an existing workspace opens and is rewritten once, with the old files removed; a second import of the same spec updates only what changed; a modified `restbook.json` is reported and never silently overwritten; a large body lands on disk; a `.bru` file and an Insomnia export both import |
| `0.4.0` | **theming and one type scale** | The classic theme pack (`U66`: Dracula, Nord, Gruvbox, Tokyo Night, Catppuccin, Solarized, each with `highlight_theme`) and the one type scale the `0.1.11` lane was cut for but never shipped (`08-qol-backlog.md` 6.6). Bruno shipped three packs in the same window, so the shape is proven | Every pack selects, applies, survives a reopen; a JSON body's keys and strings differ per theme and repaint on a switch; the rem helpers and `Metrics` derive from one source; one `--preview all` capture per theme |
| `0.4.1` | **the request editor's missing affordances** | What `0.2.2` deferred, plus the small wins the competitor pass surfaced: **Settings › Network** over the existing `B11` config (Bruno's proxy/requests revamp, #9724); a per-row **`secret`** flag with a plaintext warning, which Bruno and Insomnia spent a dozen PRs on (#9532, #9418, #10509, #10510, #10519); **omit a default header** for one request (#8990); **Set as variable** from a selection (#9419); the **hover tooltip** naming a reference's winning scope (Insomnia #10583); **prettify the request body** (#8555); **fuzzy palette matching** (backlog 5.1); the **template token strip** (`U68`) | Secrets are marked where they are typed, not only in Environments; a default header can be dropped for one request; hovering a reference names its scope; a body can be prettified without leaving the tab; a URL that carries `{{…}}` names each token beside the field and marks the unresolved one in danger |
| `0.4.2` | **the response pane, widened** | A JSONPath/XPath **filter** row (Yaak #755) and a clickable **path breadcrumb** (#653, #689); a **binary preview** for images and PDF (Bruno #9000); a body decoder tolerant of multipart, preambles, and cut-off bodies (Yaak #821); a **Timings** view once `B25` lands; save-body-to-file (`U57`) if `B19` landed in `0.3.4`; completion-list scrolling (`U36`) and more generator shapes (`U37`) | A filter narrows a large body without decoding it twice; an image response renders; a truncated multipart body shows what arrived; a timing shows send → TTFB → body |
| `0.4.3` | **the remaining small things** | Export a folder or a selection (Insomnia #10689); per-part content type on a multipart body (Bruno #9754); drag to reorder tabs and rows (`U60`); create a workspace from the UI; the **Copy as…** menu (`U67`) | A folder exports without its siblings; a multipart part carries its own type; a tab can be dragged; the copy menu lists every format from the tab strip and from the keyboard, and its trigger reads as open while the menu is up |
| `0.5.0` | **request panel redesign** | **Pre-work, behaviour-neutral, suite green**: `panels/request.rs` (~1,680 lines) splits into `tabs.rs` (tab strip, menu, labels) and `url.rs` (URL row, completion popup), leaving `mod.rs` the panel and its render — the same treatment `response.rs` gets in `0.2.8`. Then the editor's layout, aimed at the mainstream clients (a reference capture is required before the first line). **This is the one lane that is not "minor"**, which is why it sits past `0.4` | Biggest visual change, and the one most likely to churn while the save behaviour is still moving; the split lands first because a layout rewrite reviewed over a 1,680-line file cannot show a relocation from a rewrite |

`0.2.0` carries its own behaviour-neutral preparation, because the old structure lane no longer owns a version: the tree model moves to `collections/tree.rs` and `07-flows.md` gains the flow tables before the save and move behaviour changes, one pull request each, with the suite green before the next. The rest of that structure work is scheduled by lane rather than in one release: `preview::Pane` and the one `Command` table are `0.2.4`, and the `response.rs` split — into `display.rs` for the decode/highlight/find helpers and the `DisplayCache`, `find.rs`, `cookies.rs`, and `failure.rs`, leaving `mod.rs` the panel and its render, the way `collections/` already has `tree.rs` — is `0.2.8`. Deferred by name so it is not re-opened here: a pane-construction context waits for `0.2.5`, which rewrites every `Entity<Document>` consumer anyway; and `List`/`VirtualList` adoption for the History pane stays out (`09-gpui-kit-audit.md` §9), the collections tree having proved the flattened-list shape in `0.2.2`.

Two items that used to be unassigned now have a lane: **streamed response bodies to disk** (`B19` step 2 + `U57`) is `0.3.4`, because the engine half decides the UI's size, and **drag to reorder** (`U60`) is `0.4.3`; **signing** (R4) still blocks on certificates, not on code.

The third is a lane with no code yet: **post-response variable extraction**. `variables.rs` resolves Global, Collection, and Environment scopes, but nothing writes a value *back* from a response, which is what Bruno does declaratively and what any chain workflow needs. It is the engine half of `0.3.3` and the largest functional gap this app has against the reference clients.

`00-scope.md` already names Bruno as the reference for *offline, data ownership*: `.bru` plain text, one request per file, Git-native. That model is exactly `FolderStore`'s workspace mode, which the app can read but not yet create from the UI — which is why the workspace picker is in `0.1.3` and the collection lanes treat a destination as a path as readily as a row.

Checked while drawing the lanes up, so nobody re-opens them: history retention and the history search limit are both honoured (`send.rs` reads `history_max_entries` and calls `trim_history`; `panels/history.rs` reads `history_limit`), and quit really does flush drafts and bound edits (`save_on_close`, `flush_on_quit`, `flush_leaving_draft`).

## UI milestones

`done` means it is on disk and the app builds and runs.

| # | Deliverable | State |
|---|---|---|
| U1 | Window, theme, shell | done |
| U2 | Canvas: `DockArea` over `Document`, dockable panes, layout persisted to the data dir | done |
| U2a | Window shape: History sidebar left, Request over Response in the center split, single-panel dock titles suppressed | done |
| U3 | Request editor: params, headers, body (none/raw/form), auth (none/basic/bearer/apikey), method dropdown, counted tabs | done |
| U4 | Response viewer: status, timing, size, pretty/raw toggle | done |
| U4a | Response **headers** and cookies as inspectable tabs | done |
| U5 | History pane: search, recorded on send, row click restores the whole request and the stored response | done |
| U6 | Panes report intents as events instead of reaching into siblings | done |
| U7 | Widget extraction: kv table as its own module, format helpers unit-tested | done |
| U8 | Multipart and binary body editors | done |
| U9 | Environment editor + variable inspector with scope precedence shown | done |
| U10 | Collections pane: nested folders, drag to reorder, search | done (reorder via up/down) |
| U11 | Tabs: several requests open at once, one `Document` per tab | done (one `Document` per tab) |
| U12 | curl paste, keyboard shortcuts, command palette | done |
| U13 | Zaku-style visual pass: segmented request tabs, dense sidebar tree, one-line response header with gutter, palette roles | done |
| U14 | Window chrome: custom titlebar (workspace chip, window controls), window-wide status bar, dense 26px tree rows, unsaved markers on tabs | done |
| U15 | Sidebar becomes a saved-things explorer: single Collections pane, `+` menu (New Request / Folder / Collection), filter, environment chip; History moves per-request | done |
| U16 | Save / Save As: a Save control on the request, `Ctrl+S`, update-in-place when a tab is bound to a collection node | done |
| U17 | Unsaved drafts: open unsaved tabs persist across restarts and appear as an Unsaved list in the sidebar. A draft row is minted at Send now, so a tab is persisted only once it is sent (`0.2.5`) | done |
| U18 | Layout versioning: `layout.json` carries an app-owned version, so a default-arrangement change is not overridden by a stale saved layout | done |
| U19 | Storage modes: a workspace found by marker wins over the per-user database, named in the status bar | done |
| U20 | Request Settings tab: timeout, follow-redirects, and insecure TLS, all folded into `RequestDef` | done |
| U21 | Action confirmations: a transient workspace flash for save/create/delete/rename/import, routed from panes that have no `Window` to notify through | done |
| U22 | Settings view: an app-level preferences dialog (`settings.json`) with pretty-print and history-limit, plus read-only storage facts; opened from the titlebar menu and the palette | done |
| U23 | Theme as a data file: a JSONC theme (`crates/app/themes/default-dark.jsonc`) embedded with `include_str!`, overlaid by `<data dir>/themes/<name>.jsonc`, carrying both colors and a `metrics` block (font sizes, row/bar heights, padding); panes read `Metrics` instead of `px(…)` literals | done |
| U24 | Zoom and appearance: `Metrics::scaled` as the one multiplier behind `Ctrl+=` / `Ctrl+-` / `Ctrl+0` (also palette commands), and a System/Light/Dark switch plus theme picker in Settings, applied live through a workspace observer | done |
| U25 | First-click Send: opening a saved row or a history pick writes the request into `Document` on the same tick, so Send is armed without a second click | done |
| U26 | Syntax highlighting: the raw request body is a code `EditorState` (grammar follows the mime) and the response body resolves per-line highlight runs once into the display cache; `gpui-kit`'s `tree-sitter` / `tree-sitter-html` features carry the grammars, so no new dependency | done |
| U27 | Live response state: a derived `ResponseState` (Idle / Fetching / Canceled / Completed / Error) on `Document` with a wall-clock start and frozen send stats; the response pane owns a 100 ms heartbeat that repaints the elapsed clock and byte count while a request is in flight, stopping the instant `pending` clears | done |
| U28 | Selectable, copiable response: each body row is a `SelectableLine` over the public selection API (paints the highlighted `StyledText`, keeps the gutter a sibling so a drag copies body text only), the large-body fallback is a `SelectableText`, and the header/status summary is both selectable and paired with Copy buttons | done |
| U29 | `{{…}}` completion: variables and generators suggested while typing a reference — the raw body uses the kit's completion popover (`EditorState` has a provider hook), the URL bar and the key/value rows draw their own list because `InputState` has none; secret values are masked | done (URL bar, raw body, and key/value rows) |
| U30 | Send-time generators: `{{$uuid}}`, `{{$uuid7}}`, `{{$timestamp}}`, `{{$timestampMs}}`, `{{$isoTimestamp}}`, `{{$timestamp('FMT')}}`, `{{$randomInt}}`, `{{$randomBoolean}}`, `{{$randomAlphaNumeric}}` | done |
| U31 | Shortcut hints read from the live keymap: `actions::shortcut(&dyn Action, window)` formats the highest-precedence binding with `Kbd::format`, so a tooltip shows `⌘⏎` on macOS and `Ctrl+Enter` elsewhere, and a hint cannot drift from its binding. Palette rows, Send/Save/Save As/New tab tooltips, and the response idle line use it | done |
| U32 | `Ctrl+N` / `Ctrl+P` as next/previous: bound to `SelectDown`/`SelectUp` in the palette's `"Command"` context (so they do nothing elsewhere) and handled by both completion lists, alongside Up/Down | done |
| U33 | `ctrl-space` opens the raw body's completion list: one `KeyBinding` for the kit's `ShowCompletions`, scoped to the editor's key context so no other input sees it (`Ctrl`, not `secondary`, because `⌘Space` is Spotlight) | done |
| U39 | First-save dialog and saved-request rename: a draft asks for a name (prefilled `METHOD url`, so Enter keeps the old result) and names the destination the sidebar selection implies, instead of saving silently under a generated label; a saved request gains Rename beside its row, and a rename is a label change only | done |
| U40 | Icon vocabulary: `src/icons.rs` names `gpui_kit::assets::IconName` (the full Lucide catalog, via `AllAssets`), the two explicit sizes, and the pane-title shape; rename becomes `Pencil`, delete `Trash`, the Environment pane `Braces`, History `Clock`, an outcome `CircleAlert`/`CircleCheck` instead of a bare `×`, and the status bar says which storage mode it is showing | done |
| U41 | Log sink: `src/logging.rs` tees `env_logger` to stderr **and** `<data dir>/restbook.log`, so a GUI run with no terminal still leaves a file; `RESTBOOK_LOG_FILE` moves it, `RUST_LOG` sets the filter, and the engine's `eprintln!` warnings (store, variables) became `log` calls so they reach the same file | done |
| U42 | Keybinding table as data: `actions::bindings()` returns every `KeyBinding`, `main` installs it with one call, and a unit test builds it, because `KeyBinding::new` parses eagerly and panics on a bad keystroke or context. Fixed the `ctrl-space` context, which copied the editor element's `Input mode=editor` string into a binding and crashed the first launch (the predicate grammar needs `Input && mode == editor`) | done |
| U43 | One home per number: the response header owns status, duration, and size, so the status bar stopped repeating them; it keeps the storage chip, the environment, the last sent URL, and engine messages (`chrome::Status` lost `status`/`duration`/`size`) | done |
| U44 | Readable bodies and honest copy buttons: a raw (or oversized) body is one selectable, syntax-highlighted block that scrolls in both directions instead of a clipped nowrap row; the header groups each copy button with what it copies — `[JSON ⌄] [copy body]` only on the body tab, then the summary, then `[copy summary]` — with distinct glyphs and tooltips | done |
| U42b | Panic hook: `logging::init` installs one, so a crash is written to the log file (with a stack under `RUST_BACKTRACE`) instead of vanishing with the missing stderr; the default hook still runs, so a terminal run is unchanged | done |
| U46 | Response history as a sheet: the response header's clock control hands the request's hits to the workspace, which opens them in a right-side sheet (deferred from render), so the list is no longer a dropdown clipped at the window edge and it scrolls | done |
| U47 | Real tab closing and a deliberate start: closing the last tab empties the editor to a “No request open” state instead of silently resetting it, the close button works on every tab, and the window opens a blank request rather than restoring the last draft (drafts stay in the sidebar's Unsaved list and reopen from the store) | done |
| U48 | Always-reachable History: a titlebar clock button and a titlebar-menu item reveal the global History pane, which was previously only reachable through the command palette or after a send | done |
| U49 | Interaction log: every intent (commands, tab changes, history picks, response tab/format, copies) is a `debug` line on `restbook_app::ui`, and each send logs its outcome plus a bounded one-line body preview on `restbook_app::send`, so a debug capture is a transcript a bug report can attach | done |
| U50 | The log is findable, not guessed: `logging::file_path()`/`tail()` expose the file that `init` actually opened, the titlebar menu copies its path or the last 200 lines (with a flash), a failed send's error banner has copy-log and capture-debug buttons, and Settings → Storage names it beside the other storage facts | done |
| U61 | Quiet ordinary log: `restbook.log` carries startup facts, warnings/errors, panics, and one send outcome; a start over 1 MiB rotates it to `restbook.log.1`. The transcript moved behind an opt-in ten-minute debug capture (`restbook-debug-<timestamp>.log`), triggered from Settings → Storage or a failed send, with its path copyable and the file deleted on the next launch. `RUST_LOG` remains the developer always-on switch and outranks the window | done |
| U62 | Bruno request YAML: `.yml` files are no longer assumed to be OpenAPI; `info` + `http` is detected by envelope and imported as one request (method, URL, headers, merged query rows with disabled state, body, timeout/redirect settings). `auth: inherit` imports as the `Inherit` state, so the request takes its collection's auth | done |
| U63 | Response error view: a failed send owns the pane — a classified title and cause (DNS, TLS, timeout, refused, proxy, URL, variable), the attempted method and redacted URL, elapsed time and bytes received, the raw engine detail on demand, and Retry / Copy error / Copy log / Capture debug. The transport keeps reqwest's `source()` chain so the cause is real rather than guessed | done |
| U65 | The import says nothing while it works | **done.** The file pick left an unchanged window until the report appeared, seconds of it on a 29 MB document, which reads as a hang. `Workspace::show_import_busy` pushes one kit notification — *Importing*, the file name, a spinner and the step — from the pick through the store write, keyed by `ImportNotice` so the saving phase replaces the reading one instead of stacking. Closing it sets a flag that `import_file` checks between its two background steps, so a cancelled import drops the parsed document and reports it rather than returning silently; the store write cannot be interrupted and is reported without a cancel. `import_busy` gates a second pick while one runs |
| U51 | History survives a reopened tab: a saved request that is closed and opened again starts with no response, so the header (and the history control next to it) was not drawn and its stored sends looked deleted. The idle state now offers “Earlier sends (N) · last 200 · 3 minutes ago”, and a queued adoption is no longer folded back out of the still-stale widgets, which used to relabel the tab “(new request)” for a frame | done |
| U45 | Horizontal scroll for the numbered body: the pretty rows sit in an `overflow_x_scroll` scrollport whose content is at least as wide as the widest line, measured once when the body is decoded (not per frame), so a long line scrolls instead of clipping and the gutter rides the same scroll. `uniform_list` still virtualizes vertically, and Raw keeps its own both-ways block (U44); both axes are asserted headlessly | done |
| U52 | Right-click a row: a collection, folder, or saved request opens the same menu as its ellipsis at the pointer position, with one builder serving both triggers; Move up/down are disabled wherever a move would be a no-op (the ends of a sibling list, and collections, which sit at the top level) | done |
| U53 | Dock toggles in the status bar: the sidebar and the History + Environment dock get buttons at the window's bottom corners (`PanelLeft` under the sidebar, `PanelRight` under the tools dock), each with its shortcut read live from the keymap (`secondary-\` / `secondary-/`), replacing the removed titlebar History button. Opening flashes a confirmation, and the tools toggle re-reads `is_dock_open` so a dock that stayed shut reports an error instead of claiming success | done |
| U54 | Per-OS branding: one `icons/restbook.svg` source is rasterized by `scripts/icons.sh` into the `.ico` (embedded in the Windows exe by `build.rs`, with VERSIONINFO and an `AppUserModelID`), the `.icns` for the macOS bundle, and the hicolor PNG set for Linux; `branding::APP_ID` is the identity the installer and the `.desktop` file must both match | done |
| U55 | Request-panel redesign: engine-supplied default headers (`Accept`, `Accept-Encoding`, `User-Agent`) fill what the user did not override and are listed read-only under **Headers → Default headers** (a collapsed disclosure, so the table stays the user's); Raw bodies choose a language preset (JSON/XML/Text/HTML) instead of a `Content-Type` header, with the mime shown as a hint; Paste cURL moves into the tab strip beside `+` and the titlebar menu, and a successful import opens the Save As dialog when a collection is selected; **Copy as cURL** (`secondary-shift-c`) exports the live request through `curl::to_curl` | done |
| U59 | History filters: a filter menu beside the search box setting method, status class (`1xx`–`5xx`), and a sent-within preset (24 hours / 7 days / 30 days), with checked items as the state and *Clear filters* to reset; the narrowing lives in `HistoryFilter` and is applied by the store before its row limit, in both scopes and both storage modes | done |
| U66 | Classic theme pack, and text that follows the theme | A set of built-in palettes — Dracula, Nord, Gruvbox, Tokyo Night, Catppuccin, Solarized — embedded beside `crates/app/themes/default-dark.jsonc` with `include_str!` and listed by name in Settings › General › Theme, instead of only *Built-in* plus whatever a user dropped into `<data dir>/themes/`; a user file of the same name still wins. A built-in theme's `appearance` **pins the switch**: a file declaring `"appearance": "dark"` selects Dark and cannot run under System, because a light OS would fall the dark file's roles through to the component light theme and the palette would read as half-applied — the bug found trying Dracula, where the only way to see it was to pick Dark by hand. The syntax `highlight_theme` joins the overlay: `ColorRoles` gains a syntax block and `sync_component_theme` sets `Theme::highlight_theme`, so JSON keys, strings, numbers, and comments on the request raw body and the response body paint the theme's colours instead of the kit's fixed one — the "stale" text | Every pack theme selects, applies, survives a reopen, and shows its name in the dialog title; choosing a dark theme sets the switch to Dark (a dark theme under System is fixed to Dark, never left half-applied, and switching back to System returns to the built-in); a JSON body's keys, strings, and keywords differ per theme and repaint live on a switch; one `--preview all` capture per theme |
| U67 | **Copy as…**: one menu for the request's clipboard formats | A `SquareCode` icon button in the request tab strip, beside **Paste cURL**, opening a dropdown of the live request as **cURL** (keeping `secondary-shift-c` as the fast path), **HTTP/1.1 raw**, **JavaScript `fetch`**, **Python `requests`**, and **HAR**. Each format is a pure function beside `curl::to_curl`, so the snippet and the request the engine sends cannot disagree; a row is disabled while the URL is empty, with the reason in its tooltip. The trigger carries a tooltip and stays visibly open while the menu is up, and Escape returns focus to it. The response pane reuses the same trigger for its own rows in a later lane | 0.4.3 |
| U68 | **Template tokens, named beside the field** | The URL row is a single-line `InputState`, and the kit highlights text only in `LayoutMode::CodeEditor` — which is the raw body's `Editor`, not this field — so a `{{…}}` cannot be coloured *inside* the URL without turning it into an editor and losing the clean button, the single-line caret, and the completion list anchored to it. Instead, when the URL holds at least one `{{…}}`, one muted line beneath it lists each token as a chip coloured by kind (scope variable, `$generator`, `chain:`), with the winning value and its scope in a tooltip; a name nothing answers is a danger chip and **replaces** the "Unresolved variables: …" sentence, so the same fact is not stated twice. The same component renders for a header or param value while its row has focus. The scan is `ScopedVars`/`chain_reference`, so the strip and Send agree about what a token is | 0.4.1 |

### UX milestones (behaviour-changing)

`U` items add surface; `X` items change what the app *does*. Each one either
redefines a habit a user already has, or has to migrate state that is already on
disk (`layout.json`, `settings.json`, drafts in the store). They therefore need
a decision before code, and a migration (or a bumped `LAYOUT_VERSION`) when they
land. Ordered by how much of the current behaviour they invalidate.

| # | Deliverable | What it changes |
|---|---|---|
| X1 | Responsive width policy | The app has no per-split minimum: `gpui-base` floors every dock and every centre slot at `PANEL_MIN_SIZE` (100 px) and exposes no `size_range` to the app, so panes were designed to survive that instead. **Done**: `workspace::layout_policy` gives every region its usable width — a centre pane 340 px, each dock 400 px — and derives the window floor from the centre alone (340 px stacked, 680 px side by side), because the docks collapse (`sync_dock_fit`) before a pane is squeezed. A resize drops the tools dock first, then the sidebar; an auto collapse is not persisted, so `layout.json` records the user's intent and the fit is re-derived on the next launch. The kit's 100 px dock floor is still accepted for a manual drag — the window minimum, not the split handle, is where the usable width is enforced. |
| X2 | One `Document` per tab | **Done.** `Workspace` keeps `documents: HashMap<TabId, Entity<Document>>` plus an `empty_document`; `Tab` carries only its identity and request. A send is recorded against its `TabId` and every write targets that tab's document, so a late response lands in the tab that sent it (audit §7.1). Each pane keeps per-tab view state — the request editor tab, the response Body/Headers/Cookies tab, and the body scroll — keyed by `EntityId`. Closed alongside: an OAuth token fetched for one tab stays with it, and a history pick repoints `last_url`, opens its own tab unless the active one is pristine, and resolves the row's owner. Recorded as open in `07-flows.md`: pretty/raw, find, and failure details stay shared across tabs (B5), and the per-tab view maps are not pruned on close (backlog 3.13) |
| X3 | Save and quit semantics | **Done.** A close is now cancellable (`save_on_close` returns `false` until the user answers), which is what made the prompt possible: the old `on_window_should_close` always returned `true`. `settings.save_on_quit` is `Ask` (prompt), `Always save`, or `Don't save`; `Ask` lists the dirty bound tabs, offers *Save and quit* / *Discard and quit* / *Cancel*, and a *Remember my choice* tick writes the answer back to Settings. `save_dirty_bound_tabs` writes each dirty bound tab through `CollectionsPanel::save_request_at` without switching to it — `flush` alone only wrote drafts, so the edits used to be lost. The one path this cannot cover is a quit that closes no window (`App::quit`, e.g. the update installer): gpui-pre awaits those observers and they cannot be cancelled. |
| X4 | First run and empty states | U47 chose a blank request over restoring the last draft, and drafts reopen only from the sidebar's Unsaved list. The **idle response**, **empty sidebar**, and **no-hit history** are done: each names the next actions with their live, per-OS shortcuts (`panels/empty.rs`; `ResponsePanel::render_idle`, `CollectionsPanel::render_list`, `HistoryPanel::render_hits`). What a new window opens on is decided: a first run installs `layout_policy::Docks::FIRST_RUN` — Collections alone as the sidebar, Request over Response stacked in the centre, the tools dock opened on demand — through `persistence::default_layout`, which `Workspace::new` starts from, `layout.json` persists, and Reset Layout restores |
| X5 | One command table | The palette, the titlebar window menu, and `actions::bindings()` are three hand-kept lists (audit §5.2), and there is no View menu for a `PanelName` grid. Deriving all three from one `Command` table (plus `Command::FocusPanel`/`ClosePanel`, backlog 3.3) changes where a command is discoverable rather than adding one |
| X6 | Keyboard and focus policy | `Tab` already accepts in the completion lists (the URL bar and key/value rows stop the key so the input does not also indent; `0.1.3`, U35). Rename now has `F2`, scoped to the Collections pane's key context so it never fires over a body input. The focus cycle is `F6`/`Shift+F6`: it walks `PanelName::all` order, wraps at both ends, and reveals a closed dock before the pane takes focus |

### Not yet

Candidates discussed after U30, roughly by value. The detailed rationale lives
under [“Next”](05-ui-guide.md#next-completion-generators-and-keys) in the UI
guide.

| # | Deliverable | Notes |
|---|---|---|
| U36 | Scroll the completion list to the selection | A 9-item generator list fits; 140 faker names would not |
| U37 | More generator shapes toward Yaak | `hash.*`, `base64.*`, `url.*`, `regex.*`, faker names — the `Generators::call` dispatch is the seam |
| U57 | Save response body to a file | `ResponseBody::File` exists (B18 step 1) but nothing in the UI can write one, so a downloaded body only lives in memory |
| U60 | Drag to reorder | Tabs and collection rows reorder only through the context menu's Move up/down (backlog 1.8). Drag is the gesture users try first |

Already scheduled or shipped, so no longer a candidate here: `U34` is in `0.2.6`, `U35` shipped in `0.1.3`, `U38` is in `0.4.2`, `U56` shipped in `0.1.4`, `U59` is in `0.1.8`, and `U64` shipped in `0.2.5`.

### Ordering notes

- **U4a is done**, with the Body/Headers/Cookies tab bar and the format
  control. The bytes were already in `ResponseRecord.headers`, so it was a
  render, not plumbing.
- **U5 is done, including the restore.** `HistoryEvent::Picked { id }` hands the
  row to the workspace, which calls `Store::get_history` (backend B6) and gives
  the editor the whole `RequestDef` — params, headers, body, auth — so a row can
  be re-sent as recorded. The stored response is shown without sending. This is
  the one place where the two plans were order-dependent; see
  [`03-backend-plan.md`](03-backend-plan.md).
- **Storage location.** History and the layout live in the per-user data
  directory (`%APPDATA%\restbook`, `~/Library/Application Support/restbook`,
  `$XDG_DATA_HOME/restbook`), overridable with `RESTBOOK_DATA_DIR`. SQLCipher is
  the app's default store, so `history.db` is encrypted; a
  `--no-default-features` build falls back to plaintext JSONL in the same
  directory. Legacy files from the old working-directory `.restbook/` are
  migrated once.
- **U8** reuses the same table widget the params and form-body tabs use; the
  model already carries `Body::Multipart(Vec<FormPart>)` and `Body::Binary`,
  so this is editor-side only.
- **U11** is the one item that changes the canvas shape: a `Document` per tab
  means the panes observe *the active document*, not *the document*. The panes
  do not change at all — they already take the document in their constructor.
  Only `workspace/` grows.
- **U8/U9/U10** are additive and can be done in any order; each is one pane or
  one widget.
- **U8 is done** with `parts_table.rs`: multipart rows carry name, value-or-path,
  mime, and enabled; binary is one path input. Both restore through
  `apply_request`, so a history pick no longer degrades them to `None`.
- **U9 is done** as two modules. `variables.rs` owns environments, globals, and
  the active selection over the store; `panels/environment.rs` edits them and
  renders the inspector, naming the scope that won each `{{name}}` and flagging
  the unresolved ones. Shared reference walking lives in `variables.rs` so the
  request pane can reuse it.
- **U10 is done** without drag-and-drop: reordering is up/down buttons beside a
  row. Everything else in the milestone — nested folders, search that keeps
  ancestors, all CRUD persisted immediately — is in place.
- **U11/X2 are done: one `Document` per tab.** `Workspace` holds a document per
  open tab and swaps the active one into every pane, so the panes still observe
  *the active document* and changed only through `set_document`. A send is bound
  to its `TabId`, so a response that arrives after a switch lands in the tab that
  sent it. The honest per-tab view list and the remaining shared state live in
  `07-flows.md`.
- **U29** lives in `completion.rs` and has two entry points on purpose. The raw
  body is an `EditorState`, which the kit gives a `CompletionProvider` hook, so
  the kit's own popover owns arrows/Enter/Escape. The URL bar is an `InputState`
  with no such hook, so `Autocomplete` holds the reference under the caret and
  the request pane draws a `deferred()` list under the field and routes the
  keys. Both share one `suggestions()` so the two lists cannot disagree.
  `is_completion_trigger` answers `true` for every edit: the kit's own latch
  goes stale on backspace, and an empty answer is what closes the popover.
  Typing `$` narrows the list to generators, because a `$`-token can only be one.
- **U29** accepts by writing the whole `{{name}}` over the partial text, so a
  reference is always closed. The replaced range extends over a `}}` the code
  editor's auto-close inserted after the caret: typing `{{` yields `{{|}}`, and
  stopping the edit at the caret would leave the pair behind as `}}}}`. The
  write is deferred a tick because `InputState::replace` emits
  `InputEvent::Change`, which comes straight back to the same subscription, and
  an entity cannot be updated while it is being updated.
- **U29's Enter path is belt and braces.** For the two `InputState` surfaces the
  kit's `enter` binding accepts through `PressEnter`, with a key-down filter as
  a fallback for a miss. The raw body cannot use a key-down fallback: its
  binding is multi-line and inserts a newline first, so the editor registers a
  keystroke interceptor that accepts before dispatch and stops propagation only
  when a row was accepted. `accept_body_completion` routes the action exactly as
  the kit would and, if the overlay handler is not installed yet, writes the
  first item with `insert_completion` — the same call a click makes. With no
  reference open the interceptor does nothing and Enter still breaks the line.
- **U29** also covers the value field of a key/value row (`params`, `headers`,
  `body → form`). Each row owns its `Autocomplete` and subscribes to its own
  input, so it is found by input identity rather than by list index and a
  removed row simply drops its subscription. The key field gets no list: a
  header or parameter name does not interpolate.
- **U30** is a `$`-prefixed token in the same braces. A generator is the clock
  and a seeded counter only — no stored value — so it lives in
  `core::generator` beside the template engine, and `prepare_with`/`resolve_with`
  take one so a test can fix the clock and the draws. A `$`-token never consults
  a scope, so a user variable cannot shadow it. The same rule keeps the
  inspector quiet: `variables::references` skips every `$`-prefixed name,
  because only a scope lookup can be unresolved, and a generator is rendered at
  send time.
- **U31 is a display concern only.** The keys were already bound; what was
  missing was showing them. `shortcut()` asks the window for the binding that
  would fire, so the label is derived rather than typed, and the one
  OS-formatted string comes from `Kbd::format` (no separators on macOS, `+`
  elsewhere). The palette's command table therefore holds the action, not the
  formatted key — its right column is computed.
- **U32 is context-scoped on purpose.** `ctrl-n`/`ctrl-p` are bound in the
  palette's `"Command"` context, not globally, so they cannot steal a key from
  an input, and they are the literal `ctrl-` stroke rather than `secondary-`,
  because on macOS `secondary` is `cmd` and `⌘N` is a window command. The
  completion lists match the same literal pair in their own `on_key_down`
  filters, because an `InputState` has no overlay action routing.
- **U33 needed no app-side handler.** The kit's `Editor` already registers
  `on_action_show_completions`, so the only missing piece was a binding. It is
  scoped to the editor's own context — the element sets `Input mode=editor`,
  and the binding predicate says the same thing as `Input && mode == editor` —
  so the same stroke still does nothing in the URL bar, a value field, or a
  plain textarea, and none of those could show that popover anyway. It is
  `ctrl-`, not `secondary-`, because `⌘Space` belongs to Spotlight on macOS.
- **U34 is inheritance made visible, not a second fallback.** A saved request's
  auth is an explicit `Inherit` state, and the Auth tab names what it resolves
  to, so nothing changes silently when the collection gains an auth kind. The
  same rule at the other end: a collection's variables, headers, and auth are
  edited once, in the Collections pane's settings disclosure, rather than given
  a pane of their own — the request editor only ever *shows* what it inherits.
  Both docs' Send guard and inspector tests already treat an inherited name as a
  normal win for its scope, so the lane adds a producer and a display, not a new
  resolution rule.
- **U42 fixed a launch crash that no build could catch.** The `ctrl-space`
  binding had been written with the element's context string, and
  `KeyBinding::new` parses its arguments eagerly and unwraps, so the first real
  run panicked during `cx.bind_keys` — a cold path that neither `cargo build`
  nor a UI-less test ever reached. Moving the table into `actions::bindings()`
  makes a unit test reach it, and keeps every keystroke in one place for the
  next key that needs adding.
- **U42b is the reporting half of U42, and came from its report.** The panic printed to
  stderr and the window never appeared: from a detached launch the file would
  have said nothing at all. So the sink now also owns panics — one hook in
  `logging::init`, logged before the default hook prints. It is a *reporting*
  fix, not a recovery one: the process still dies, only visibly.
- **U43 is about ownership, not trimming.** `200 OK · 549 ms · 13.3 KB` is the
  response's own verdict, and it belongs in the response's header, where it sits
  beside the body it describes. Printing the same three values in the window
  footer made the footer read as a duplicate of the pane; the footer keeps what
  the pane cannot say — which URL went out, and why nothing did. Nothing was
  deleted from the model: `ResponseRecord` still carries all of it.
- **U44's horizontal scroll hinges on three properties.** GPUI computes a scroll
  container's content size as the union of its *children's bounds*, so a
  stretched child reports the pane width and there is nothing to scroll to. The
  block has to be a flex row (`display: block` is the `div` default, where a
  child stretches), the row has to be horizontal, and the child must not shrink
  (`flex_none`); a shrinkable child stops at the scrollport even as a flex item.
  The render test asserts the content box is wider than the viewport, so
  dropping any of the three fails. The block also gets the whole-text highlight
  runs, so raw keeps its colours — the old fallback painted plain text.
- **U44 grouped the two copies by referent.** Both were a bare `Copy` glyph at
  the end of the strip, which left the reader guessing which copied what. Each
  now sits next to its subject (`[JSON ⌄] [copy body]` … `summary [copy
  summary]`), the body pair only appears on the body tab (the other tabs show no
  payload), and the tooltips name the contents instead of the pane.
- **U39 asks at the one moment the answer is unguessable.** A silent first save
  picked `METHOD url` as the name and took whatever collection was selected as
  the destination; both are cheap to confirm and expensive to repair later
  (rename is a second, less obvious action). So the draft save shows both and
  lets Enter accept them. A *bound* tab still saves silently on `Ctrl+S`,
  because it already has a name and a parent — asking there would be a
  keystroke of friction on every save. The name is a **label**: `rename_item`
  changes `SavedRequest.name`, never `request`, so the stored `RequestDef` and
  its URL are untouched and a rename cannot alter what is sent.
- **U39 defers, it does not open in the handler.** `Ctrl+S` and the row menus
  reach the workspace through `cx.subscribe`, and `RequestEvent::Save` carries
  no `Window` — so the handler sets `pending_save` and `render` consumes it with
  `window.defer` to call `open_dialog`. Opening the dialog inside `render`
  would land before the element tree is built; the deferral puts it after.
- **U39 keeps the name input on the workspace.** A dialog's content closure is
  re-run on every notify, so an `InputState` created inside it is a new entity
  each frame and the caret resets on the first keystroke. `save_name` is one
  `Entity<InputState>` on `Workspace`, prefilled in `open_save_dialog` and
  handed to the `Input` element. The confirm closure returns `false` for an
  empty name, which is the dialog API's "do not close": the field stays up
  with the user's cursor in it.
- **U40 is one vocabulary, not a new icon set.** The glyphs were already
  `gpui-component`'s; what was missing was a single place that says which one a
  surface uses, at which size. `Replace` (two arrows) for Rename and `Close`
  (`×`) for Delete and for a failed flash were the visible drift. Sizes were
  literals in six files (11, 12, 13, 14); the 11px status-bar glyphs were the
  odd ones out, and the pane titles were three copies of the same wrapper.
  Everything now goes through `src/icons.rs`. Two names it needs — `Pencil`,
  `Trash` — are not in the default component bundle, so `main.rs` installs
  `AllAssets`; a name that is not embedded does not fail, it just paints
  nothing, which is why the icon set is a module rather than string literals at
  the call sites.
- **U41 is about the sink, not the levels.** The app had no logger problem so
  much as a visibility problem: a GUI binary launched without a console drops
  stderr, and `main.rs` had no `log::*` call at all, so nothing was ever
  written anyway. `env_logger` still formats; `logging::init` swaps the target
  for a tee, so a terminal run keeps its live output and a detached run leaves
  `restbook.log` beside `settings.json`. The default filter keeps `debug` off
  (a bug report's file stays small) and that is the usual reason a freshly
  added line does not appear — set `RUST_LOG` for it. `restbook-store` gained
  the `log` facade so a skipped collection is a line in that file rather than
  an `eprintln!` nobody sees.
- **U12 is done**: `restbook_core::import::curl::parse` turns a command into a
  request (it moved out of the app into `core/import/` with the other
  importers), the palette routes all eight commands through one workspace
  callback, and every binding is in `main.rs`.
- **U13 is a look-and-feel pass, not a new feature.** The open-request tabs moved
  into the request pane and became a segmented strip (`GET | name | ×`) instead
  of pills on a window-wide bar; the sidebar grew icon actions and a method
  badge; the response header collapsed to one line (`Body | Headers | Cookies`
  … `JSON ▾ · status · time · size`) over a line-numbered body; the kv rows use
  a checkbox and bordered inputs. `theme.rs` gained named roles (`tab_bar`,
  `tab_active`, `sidebar`, `hover`, `selected`, …) so a pane reads `palette`
  instead of `cx.theme()`. Self-chromed panes return `inner_padding() == false`
  to remove the seam above their own header.
- **U14 is chrome, not a pane.** `main.rs` hides the platform titlebar
  (`WindowDecorations::Client`, `TitleBar::window_options()`); `chrome.rs`
  draws the titlebar (workspace chip, window controls) and a 24px status line
  (active environment on the left, the last exchange or the last error on the
  right). Because neither is dockable, the dock no longer owns the full window
  height: render is titlebar → dock (`flex_1`) → status bar. The open request's
  label and URL live in the request tab strip and the status bar, so the
  titlebar carries no breadcrumb of its own. The tree rows dropped to a fixed
  26px with one shared indent, and a tab that was saved to a collection and then
  edited shows a dot instead of its close button.
- **U20 is the fifth editor tab.** The three fields (`timeout_ms`,
  `follow_redirects`, `insecure`) were already in `RequestDef` and already
  honored by the transport, so this is editor-side only: a blank timeout stores
  `None` rather than `0` (a zero deadline would fail every request instantly),
  and `follow_redirects: true` is stored as `None` so a shared collection does
  not carry a field nobody changed.
- **U21 is scoped to the paths that cannot notify.** A pane with a `Window`
  could still `push_notification`, but every action is reported one way — the
  flash — so the app does not show two kinds of toast depending on how the same
  command was invoked. Panes emit `Notice`; the workspace owns the toast and its
  timer, which is also the only place that can replace a pending one.
- **U22 is a dialog, not a window.** The workspace is one entity per window and
  already owns everything a settings screen reads, so a second window would only
  duplicate state; a dialog reads the live values and escapes with one key.
  Settings are scoped to app-level choices — request-shaped options stay in the
  request's Settings editor tab, so a shared collection keeps carrying them.
- **U52 needed no trigger, synthetic or app-level.** The kit's
  `ContextMenuExt::context_menu` is the pointer API: it records the
  `MouseDownEvent::position` of a right press, and its `prepaint` anchors the
  popup there, so the row itself is the trigger and nothing is drawn at the
  pointer. Both the ellipsis and the right-click call `row_menu`, so the two
  triggers cannot disagree. Rows rendered from one call site would otherwise
  share element state, which is why the `context_menu` id is derived from each
  row's own `ElementId`. A collection is not moved by `move_item` (that walks
  `collection.items`), so its two verbs are always disabled rather than offered
  and ignored; the inline rename input keeps its own right-click menu while it
  is open.
- **U53 moved the dock toggles to the status bar because that is the edge they
  open onto.** The sidebar control sits in the bottom-left corner under the
  sidebar; the tools control in the bottom-right under the tools dock. The
  titlebar keeps window chrome — the surface a reader drags the window by —
  rather than doubling as a second toolbar. The reveal flashes a
  confirmation because an off-screen or layout-thwarted dock is otherwise
  indistinguishable from a dead button, and `toggle_tools` reads `is_dock_open`
  back so success is reported only when the dock actually opened. The two
  shortcuts are read from the keymap, not hard-coded in a tooltip, so a stroke
  cannot drift from its binding (the U31 rule).
- **U54 keeps one icon source and lets each OS take what it reads.** Windows
  needs the `.ico` inside the exe's resource section (`build.rs`, MSVC only — GNU
  `ld` drops the section), macOS the `.icns` in the bundle, Linux the hicolor PNG
  set; `scripts/icons.sh` derives all four from `restbook.svg` so they cannot
  `branding::APP_ID` is shared by the installer's `AppUserModelID` and
  the `.desktop` file, so a shortcut and a running window resolve to one icon.
- **U66 is a data-file pack plus one overlay line, not a new subsystem.** Every
  palette is a JSONC file; the pack is embedded and listed by name, so nothing
  about the loader changes beyond resolving a built-in name as well as a
  data-dir file. The one code seam is the syntax block: `body_for_display`
  reads `cx.theme().highlight_theme`, which `sync_component_theme` never set, so
  a theme recoloured the chrome but left JSON tokens on the kit's default — the
  stale text. A theme file's `appearance` must **pin** the switch rather than
  only gate its own `colors` block: a dark file under a light System falls every
  role through to the light component theme, which is the half-painted result
  Dracula showed. So the picker sets the switch from the file, and System stops
  being a way to half-apply a dark palette.

## Engine milestones

`done` means it is on disk, builds, and is covered by a test or exercised by
`devcli`.

| # | Deliverable | State |
|---|---|---|
| B1 | Workspace, `RequestDef`/`Body`/`Auth`/`ResponseRecord`, `{{var}}` templating | done |
| B2 | `prepare()`: params, headers, all body kinds, auth, timeout, redirects, TLS, header-injection guard | done |
| B3 | reqwest transport owning its tokio runtime; cancellation | done |
| B4 | `Store` trait; `MemoryStore` + `JsonlStore` | done |
| B5 | `SqlcipherStore` over SQLCipher, key from OS keyring, search by URL | done, feature-gated |
| B6 | `Store::get_history(id)` returning the full `HistoryEntry` | done |
| B7 | Restoring a history entry into the editor with body and auth intact | done |
| B8 | `Store` trait: collections, folders, environments as persisted rows | done |
| B9 | Variable scope resolution: precedence between global, environment, request, and live state | done (global + environment) |
| B10 | Non-strict preview mode: render the request with unresolved vars marked, send disabled | done |
| B11 | Proxy, custom CA, mTLS, redirect metadata in the record | done |
| B12 | Cookie jar shared with the transport | done (read, clear, and per-cookie edit/delete) |
| B13 | Import (curl, HAR, Postman v2.1, OpenAPI 3, Bruno request YAML) and export | done |
| B14 | OAuth 2.0 (PKCE, client credentials) | done (client credentials + code exchange; app wires client credentials) |
| B15 | Progress reporting: `Progress` sink + `Transport::execute_with_progress` | done |
| B16 | Offline test seam: `FakeTransport` + transport integration tests | done |
| B17 | `FolderStore`: a Git-friendly workspace on disk | done |
| B18 | Streamed response bodies to disk (large downloads, resume) | step 1 done: `ResponseBody::{Memory, File}` enum; transport still memory-only |
| B27 | Redirect credential stripping | done: a hop that changes host or scheme drops `Authorization`, `Cookie`, and `Proxy-Authorization`, and an `https → http` downgrade is refused unless the request is `insecure` |

### Planned (B19..)

Engine work only: each item lands in `core`, `transport` or `store` behind an
existing trait, so it is testable without a window (and usually without a
socket). A UI half, where one exists, is named.

| # | Deliverable | Seam and notes |
|---|---|---|
| B19 | Streamed bodies to disk, step 2 | `Transport::execute_with_progress` already counts bytes; it must spill past a threshold into `ResponseBody::File` instead of `bytes()`, honour a resume offset, and report the path in `ResponseRecord`. UI half: U57 |
| B20 | OAuth 2.0 authorization-code flow | `core/src/oauth.rs` builds the authorize URL and exchanges a code with PKCE, and `OAuthToken::refresh_token` is parsed but never used. Missing: a loopback redirect listener, the browser hand-off, refresh-on-expiry, and the app wiring (only client credentials are wired today) |
| B21 | History search and retention | Filter parameters are done: `HistoryFilter` carries methods, status classes, and an inclusive sent-at window, applied by every store before its limit. Retention by count (`history_max_entries`) and age (`history_max_age_days`, `0` keeps everything) is done, but never silent: nothing is trimmed on launch, a send no longer trims, `Store::history_retention` forecasts how many would go, and the History pane's review is confirmed with an alert dialog (or its *Keep everything* turns the single `retention_enabled` switch off). The per-entry body cap is done: `core::store::cap_entry_body` cuts a body at `MAX_STORED_BODY_BYTES` (8 MiB) when it is inserted and sets `HistoryEntry::truncated`; the 256 KiB display banner already flags such a body when it is reopened. FTS5 over the response body is done: `history_fts` indexes body text (the first `MAX_INDEXED_BODY_BYTES`, 64 KiB) and an `fts_schema_version` marker reindexes older databases once; the `MATCH` operand now names the table (`history_fts MATCH`) so the index is actually used instead of silently falling back to `LIKE`. keyset pagination is done: `Store::search_history_page` takes a `HistoryCursor` over `(received_at, id)` and the History pane appends a `Load more` page, so a page stays stable across an intervening write. `B21` is complete. |
| B22 | Collection scope in `vars.rs` | done (`0.2.6`): `VarScope::Collection` sits in `PRECEDENCE` between Global and Environment and `precedence_rank` is exhaustive, and the producer is in place — `variables.rs::resolve_scopes` fills the collection layer from the active tab's collection, and `secret_of` names the Collection scope, so a collection secret renders masked. The Request tier keeps no producer: `RequestDef` has no field to carry a name, so `Variables::scoped` still ignores its argument. Supplies U34 |
| B23 | Streamed uploads | A multipart part or a `Body::Binary` path is read whole into memory at prepare time (`PreparedBody::File`). Streaming from a path keeps a large upload out of RAM; the same threshold setting as B19 applies |
| B24 | `FolderStore` external-change detection | A folder workspace is plain files on disk, so another editor can change them while the app holds a snapshot. The app has no Git integration of its own; a user's checkout is the same hazard. Detecting a changed file (mtime/hash) before a write is the difference between a merge and silent clobbering |
| B25 | Exchange timings | `ResponseRecord` gains a timings value and `RedirectHop` gains its elapsed time, both `#[serde(default)]` so a history row from before the field still parses; the transport marks the boundaries it already has — before `send()`, after headers, after the body — once per hop. DNS, connect, and TLS timings are not available from `reqwest`/`hyper`, so the timeline is send → TTFB → body, not a browser waterfall. UI half: U38 in `0.4.2` |
| B26 | Collection-level auth and header inheritance | done (`0.2.6`, UI half U34): `Collection` carries `auth` and `headers`, both `#[serde(default)]`; `Auth` carries `Inherit` while `None` stays the enum's default, so a collection written before the field sends what it sent before; `prepare` takes `Inherited { auth, headers }` as an argument so `core` stays pure, and the send path fills it from the saved request's collection. Headers merge request rows → collection → `default_headers()`, first wins by case-insensitive name, one level only — a collection whose own auth is `Inherit` stops there. UI: the Auth tab names what `Inherit` resolves to and the Headers tab lists the inherited rows read-only, both edited in the Collections pane's settings disclosure. Import and export carry the fields |
| B28 | Export redaction | done (engine): `import::export` takes `ExportOptions` and redacts by default through `core::secrets`, the same slot list `FolderStore` uses, so both cover auth (including OAuth2 `client_secret`) and `secret` rows in environments, headers, params, and form bodies. Remaining: the export picker's “include secrets” checkbox, in `0.1.7` |
| B29 | History storage codec and row size | `StoredResponse` keeps the response body as `body_b64`, so base64 adds a third to every body before SQLCipher encrypts the page. Move the body to a BLOB and add a `body_codec` flag (plain or zstd), with a schema version bump so existing rows decode and new rows compress. `HistoryHit` gains `size_bytes` (`#[serde(default)]`), filled from `executions.size_bytes` in SQLCipher and from the response body in the JSONL/memory stores, so the History pane can show it without reading the whole entry. `Store` gains a read-only `history_stats()` returning the database bytes, execution count, and the largest stored response; the app shows it under Settings › Storage. No retention cap is added — the same history, smaller. UI half: the History row and the Storage row in `0.3.0` |
| B30 | Import cost on a large document | **done (half).** Measured on Cloudflare's document (`Downloads/openapi (2).json`, 29.8 MB, 3,934 requests, release build): the guess took 452 ms with a +137 MB heap peak, the read 539 ms with +144 MB, and the model it produced is 7 MB. The guess built a `Value` only to read the root keys and then the read parsed the same text again and walked a second DOM. `ImportFormat::detect` now reads those keys through `RootKeys`, a `serde::de::Visitor` over the root map that skips every value: one pass, no DOM, and the 137 MB is gone — the app's import peak is ~144 MB, not ~281 MB. Still open: deserialize the document into the shapes the reader needs (keeping `components` as `Value` for `$ref` resolution) instead of walking a `Value` tree, which is a smaller win over a pass that is already single. `a_large_document_parses_in_linear_time` (`import/openapi.rs`) pins cost-to-document rather than cost-to-machine: 4,000 requests in ~78 ms of guess + ~146 ms of parse in release, ~264 ms + ~491 ms in debug, on 1.5 MB. A file-size cap is `B21`'s and shipped in `0.2.5`. UI half: U65, shipped |
| B31 | Response value reuse: the `chain:` token | done (`0.3.3`, step 1): `template.rs` reserves the `chain:` prefix — `chain_reference` trims the token and returns the reference, `VarContext::with_chain`/`set_chain` carry the values one send collected, and an unset reference fails as `Error::UnknownChain` with the `Unresolved` failure kind, so the Send guard and the response pane can name the source. The prefix is dispatched before the scope lookup, so a user variable cannot shadow it, the same rule as `$`. Filling the map is the caller's job: `prepare()` stays pure. Still open: running the source request before the target, the *From response…* picker, and teaching the Send guard that a pending chain is not a missing variable |
| B32 | Response value reuse: the pre-flight | done (`0.3.3`, step 2): `core::chain` groups a request's `{{chain:…}}` references by source request, runs each source through `prepare` → `Transport` in first-seen order, reads the value at a dot path (`value_at`) and hands the map to `prepare` through `VarContext::with_chain`. The app looks a source up by its tree label in the sender's own collection (`CollectionsPanel::saved_named`, `tree::find_named`) and fails before the wire when a name or path is missing; the Send guard stops counting a `chain:` token as a missing variable. The source responses are not recorded in history, and every source resolves against the sending tab's scopes. Still open: a per-source scope so a source outside the sender's collection sees its own variables |
| B33 | Response value reuse: the picker | done (`0.3.3`, step 3): *Insert from a response…* is a dialog reached from the palette, the App menu, and the last row of the `{{` completion list (which drops the half-typed token first). It lists every scalar leaf of a response open in a tab bound to a saved request — `core::chain::paths` — and writes `{{chain:<label>.<path>}}` into the URL at the caret. Only an open response is offered: reading a stored one per saved request would decrypt a body each to draw the dialog |
| B34 | Digest auth | done (`0.3.3`): `Auth::Digest { username, password }` plus `core::digest` — the challenge parser and the RFC 7616 response for MD5, MD5-sess, SHA-256, and SHA-256-sess, over `qop=auth` and `auth-int`. `prepare()` hands the credentials to the transport (`PreparedRequest::digest`) instead of a header, and the transport answers one `401` challenge per send; a second `401` is the server's answer. The password goes through `core::secrets`, so it is redacted in an export and encrypted in `restbook.local.json`. The sample server serves `/digest`. **NTLM is deferred, not shipped**: its Type1/Type2/Type3 exchange has to complete on one TCP connection, and `reqwest` hands the socket to a pool and cannot promise the same one for the third message. Supporting it means a second send path that owns a single connection, so it is its own lane rather than the tail of this one — the next feature asked for |
| B35 | Replace `chrono` | `chrono` is unmaintained upstream (RUSTSEC-2026-0543, no patched version), and it carries every timestamp the engine keeps: `ResponseRecord::received_at`, `RedirectHop`, `HistoryHit`, the draft rows, and the RFC 3339 text a JSONL or SQLCipher row stores. Moving to `jiff` or `time` touches 28 files and one stored format, so it is a lane with a migration test that reads a row written by this version, not a dependency bump. `cargo audit` reports it as an allowed warning, so the gate stays green while the work is pending | A database and a `history.jsonl` written before the change open after it with the same instants; the whole suite green; `cargo audit` prints no `chrono` warning |

### Network settings (B11 + B12)

`core/src/net.rs` holds `NetworkConfig`: `proxy`, `extra_roots` (PEM
certificates), `client_cert` (a PEM certificate/key pair for mTLS), and
`default_timeout_ms`. `core` stays reqwest-free by default; `validate()` checks
the PEM blocks and parses the proxy URL only under the `network-validation`
feature, which `restbook-transport` enables. A bundle of certificates is read
permissively, so an empty anchor list is an error rather than a silently liberal
trust store.

`ReqwestTransport::set_config` takes a new configuration and rebuilds its client
on the next send; `ClientCache` holds the trust and insecure variants behind a
generation counter, so changing a setting does not rebuild two clients per
request.

Redirects are followed **by hand** (`redirect::Policy::none`) so each hop is
recorded. `ResponseRecord` gained `final_url` and `redirects: Vec<RedirectHop>`,
which is what lets the UI show `301 → 302 → 200` instead of only the destination.
A 303, and a 301/302 in reply to anything but GET/HEAD, drop the body and the
entity headers on the way through. Because the redirect is hand-rolled, none of
`reqwest`'s protections come with it: the transport drops `Authorization`,
`Cookie`, and `Proxy-Authorization` when a hop changes host or scheme, and
refuses an `https → http` downgrade unless the request is `insecure`.

Cookies live in one `SharedJar` per transport, a `cookie_store::CookieStore`
behind reqwest's `CookieStore` trait. reqwest's own `Jar` cannot be read,
cleared, or changed one row at a time, which is why it is not used: the
`Transport` trait exposes `cookies(url)`, `clear_cookies()`, `delete_cookie`, and
`update_cookie` so the UI can list, forget, or re-value one cookie without
touching the rest. The jar is process-wide and in memory, so a restart starts a
fresh session.

### Progress reporting (B15)

`core::transport::Progress` is a cheap, clonable sink: sent/received byte
counters, an elapsed stamp, and a `headers_received` flag, all atomics behind an
`Arc` so the transport can bump them from its I/O thread while the UI reads them.
`Progress::snapshot()` is the read side and never blocks.

The trait gained `execute_with_progress(request, cancel, progress)`.
`ReqwestTransport` overrides it: it streams the response body in chunks (rather
than `response.bytes()`), marking headers and bumping `received` as data arrives,
and reports a `Content-Length` denominator — suppressed for a response that
advertises a content encoding, because that length counts compressed bytes and
would make the counter overshoot. The whole body is still returned in the
`ResponseRecord`; this is progress reporting, not streaming-to-disk (see B18).

`execute` still exists and defaults to `execute_with_progress(.., Progress::new())`,
so a transport that cannot report progress only implements `execute`. `devcli send
--progress` drives it from a terminal and prints the counters to stderr.

### The offline test seam (B16)

`core::testing::FakeTransport` answers from a scripted `Reply` (`Status`, `Json`,
`Record`, `Error`) or a handler closure, and records every `PreparedRequest` it
was asked to send. It is always compiled — no dependencies — so a test can run
the whole pipeline (plus a `Store`) deterministically with no socket. It is the
counterpart to zaku's `FakeHttpClient`.

The real `ReqwestTransport` is covered by integration tests that drive a bare
`TcpListener`: a real send with progress assertions, upload-size reporting, and a
cancellation test against a server that stalls mid-body. Between the two, the
`Transport` seam is exercised both offline and over a socket.

### Folder workspaces (B17)

`store::FolderStore` is the Git-friendly shape: one file per request under a
workspace root, marked by `restbook.json`, with a generated `.gitignore` that
keeps the tracked tree free of secrets. A collection is a directory holding
`collection.json` (its settings and folder tree) and `requests/` (one file per
request), so a diff is one request rather than a whole collection. Local-only
state (the active environment, global variables) goes to `restbook.local.json`,
and history to a `.restbook/` state directory — both gitignored. `devcli export
<file> --workspace <dir>` writes an import into one. It sits beside `JsonlStore`
and `SqlcipherStore` behind the same `Store` trait; the app still ships SQLCipher
as its default.

History is the one plaintext hole in that model: `.restbook/history.jsonl` holds
every request and response body and `folder.rs` writes it in the clear on
purpose, in every build, so a folder workspace breaks principle 1 until `0.1.9`
moves it onto the encrypted store.

### Import and export (B13)

Every format is translated into the same one thing — `import::BulkImport`, a list
of `Collection`s, a list of `Environment`s, the names that were already present,
and a `Skip { at, reason }` per item that could not be read. Importers never
touch the `Store`: the caller saves each collection, and a partial import is
explained rather than refused.

| Format | Reads | Writes |
|---|---|---|
| curl | one command: URL, verb, headers, body, form parts, basic auth | — |
| Postman v2.1 | folders, headers, raw/urlencoded/formdata/file bodies, basic/bearer/apikey auth | yes, one collection |
| HAR 1.2 | the newest `limit` entries, minus assets and transport headers, grouped by host | yes |
| OpenAPI 3 | one request per operation: `{{param}}` paths, required query rows, a JSON skeleton from required properties | — |
| Bruno request YAML | one request from `info` + `http`: method, URL, headers, merged query rows (disabled state preserved), body, timeout/redirect settings; `auth: inherit` becomes `Inherit` | — |
| bundle | this app's own file: every collection and environment | yes |

`ImportFormat::detect` tells formats apart by shape where one suffix covers more
than one: the JSON envelopes, and `.yml`, which is either OpenAPI or a Bruno
request. OpenAPI is import-only on purpose: generating a document from stored
requests would be inventing a description of an API, and a wrong schema is worse
than none.

`devcli import <file>` parses and reports without saving:

```
$ devcli import api.yaml --verbose
OpenApi: Imported 3 requests
Petstore:
  /pets/{petId}:
    GET Read a pet  https://api.pets.test/v1/pets/{{petId}}
```

One behaviour worth knowing when reading the HAR tests: deduping keys on
`METHOD url body`, not `METHOD url`. A browser replays a URL with different
payloads, and collapsing those would silently drop requests.

### OAuth 2.0 (B14)

`core/src/oauth.rs` is pure shape-building, like the rest of the engine:
`OAuthConfig::authorize()` returns the URL the browser opens plus the `state`
and PKCE verifier to keep, `client_credentials_request()` and
`code_exchange_request()` return a `TokenRequest` (a form plus optional HTTP
basic client auth), and `parse_token_response()` reads the reply, turning an
`{"error": …}` body into `Error::OAuth` rather than a serde message.

`OAuthConfig` defaults `pkce` to `true`; a hand-written `Default` is what makes
that true, since a derive would yield `false`. The verifier and state come from
`Uuid::new_v4()` rather than a new RNG dependency.

`prepare()` never performs I/O. It adds `authorization: Bearer …` only when the
request's `Auth::OAuth2` already carries an `access_token`; otherwise it fails
with `Error::OAuth`, and cURL export emits the header only when a token exists.
The token is `serde(skip)`, so it is never written to a saved request.

The transport implements `OAuthTransport::fetch_token` by POSTing the form to
the token URL with the same client, proxy, and TLS policy as a normal send, and
prefers an OAuth error body over the HTTP status. `devcli oauth` drives both
grants; the app's Auth tab fetches client-credentials tokens, and the
authorization-code browser flow is the one part still deferred (see the
Known gaps in [`00-scope.md`](00-scope.md)).

### How a history row restores (B6 + B7)

`search_history` returns `HistoryHit` rows: method, URL, status, timing — enough
to draw the list, not enough to re-send. The full request is recovered with:

```rust
fn get_history(&self, id: i64) -> Result<Option<HistoryEntry>>;
```

`MemoryStore` indexes its vector, `JsonlStore` scans, and `SqlcipherStore` joins
`requests` and `executions`. The request itself is persisted as a whole
`RequestDef` in `requests.request_json`; rows written before that column existed
fall back to method, URL, and body, so the restore degrades instead of failing.

On the UI side, `HistoryEvent::Picked { id: i64 }` carries the row id, and
`workspace/` asks the store for the entry, hands the `RequestDef` to the editor
(`RequestPanel::adopt_request`), and puts the stored `ResponseRecord` in the
document without sending. The history pane does not change beyond the event
payload — it already owns the store. See [Ordering notes](#ordering-notes) above.

### Why B9 and B10 are one design

Scope precedence has to be visible, not implicit. B9 decides *what a name
resolves to*; B10 shows the user *which layer won* and what is still unresolved.
Splitting them produces a resolver with no way to explain itself, which is the
usual reason people distrust environment features.

Both are on disk now. `crates/core/src/vars.rs` holds `ScopedVars`: five layers
in fixed precedence, `lookup()` for the winner, `context()` for `prepare()`, and
`preview()` for the non-strict render. `crates/app/src/variables.rs` pushes
`Global` and `Environment`; `Collection`, `Request`, and `Live` exist but have
no producer yet. The workspace builds the context per send, and the request pane
lists unresolved names and keeps Send inert while any exist.

## Kept and deferred deliberately

- **Plaintext JSONL.** `devcli` writes plaintext by design, and a folder
  workspace's `.restbook/history.jsonl` did too until `0.1.9` closed it. After
  that, only the harness and the explicit `--no-default-features` fallback are

  plaintext, and both say so. The store crate must not decide which is in use.
- **No scripting.** No `pm.*`, no JS engine. This is a product boundary, not a
  scheduling decision.
- **OAuth's browser listener.** The engine builds the authorize URL, derives the
  PKCE challenge, exchanges a code, and fetches client-credentials tokens; the
  app fetches client-credentials tokens and shows the settings. The local
  redirect listener that completes the authorization-code flow in-app is the
  one piece still deferred.
- **Collection and folder inheritance.** `0.2.6` adds collection-level variables, auth, and default headers (`B22`, `B26`). Folder-level scopes (Bruno) and a workspace-level scope (Yaak) stay out until the collection form has settled; restbook's “workspace” is either a folder of collections or the database, so a third tier needs a definition before it can exist.
- **No Git integration, for now.** `FolderStore` is a plain directory a user can
  version with Git, but the app never invokes Git and holds no repository state;
  `B24`'s external-change detection is about any other editor touching the files,
  not an embedded client. A review/commit view is a `1.0.0` candidate at most —
  it would make a local-first app own repository state — and nothing before it
  may assume Git exists.
- **Other protocols.** GraphQL, gRPC, WebSocket, and SSE are outside the
  HTTP-only scope in `00-scope.md`. They are the one boundary most likely to be
  revisited far out; a change starts at `Transport`, not in the UI.

## Quality of life

> **Status:** the open items are **3.6** (a tab does not reveal its row, which
> 3.7's virtual list now makes possible), **5.4** (collection verbs in the window
> menu), **6.3** (the `restbook-ui` crate split, deferred), and **6.6**
> (moved to `0.4.0`); everything else is implemented. The per-item text is
> the record of what was wrong and what fixed it, not an open request.

The rest of [`08-qol-backlog.md`](08-qol-backlog.md) is that record, kept because
each entry names the code that makes it true.

## Reference parity

Ideas from the clients this app is measured against, with what we would actually
build. `00-scope.md` forbids vendored sources: Zaku is AGPL and is a reference
for interaction only, so every row here is "copy the idea, write our own code".

| Idea | From | What we would build | Engine/UI | Lane |
|---|---|---|---|---|
| Response value reuse | Yaak (pick a value), Bruno (declarative) | `{{chain:login.token}}` plus a "From response…" picker that writes it; the transport sends the source request first when no response exists | engine: transport + `vars` | 0.3.3 |
| Collection runner, assertions, scripted tests | Postman, Bruno | **not doing** — a runner is a test tool, and `00-scope.md` rules out the test runner and `pm.*` as a product boundary (principle 3). The only in-scope form of "chaining" is the row above: a value pulled from one response, not a sequence run on a schedule | — | — |
| Encrypted secrets in Git | Yaak | the tracked file already carries placeholders; encrypt the local values behind them (`restbook.local.json`) under the keyring key, plus an out-of-band workspace key for a teammate who needs one | engine: `FolderStore` + keyring | 0.3.2 |
| One file per request | Yaak, Bruno | one stored request per file under `collections/<slug>/requests/`, looked up by id, with the folder tree left in `collection.json` (shipped in `0.3.4`) | engine: `FolderStore` | 0.3.4 |
| Re-import a spec over an existing collection | Bruno (#9639, #9664, #9701, #9702, #9613, #9826) | match an operation by method and path, fill only what a request lacks (a required row, a body), never overwrite a value or delete a request, and show the change set before writing (shipped in `0.3.4`) | engine: import + the review dialog in `workspace/reimport.rs` | 0.3.4 |
| Digest and NTLM auth | Yaak (#667) | `Auth::Digest` plus the 401 challenge round-trip in the transport (shipped in `0.3.3`); `Auth::Ntlm` needs one pinned connection for its handshake, which is a second send path and its own lane | engine: transport + `prepare` | 0.3.3 / NTLM unassigned |
| A secret marked where it is typed | Bruno (#9532, #9418), Insomnia (#10509, #10510, #10519) | a `secret` row anywhere, redacted in export and snapshot, warned when a plaintext value sits in a header | engine + UI | 0.4.1 |
| A value that cannot be decrypted is named | Insomnia (#10755, #10756) | report the rows the key cannot open instead of dropping or rewriting them | engine: store | 0.3.2 |
| JSONPath/XPath response filter | Yaak (#755) | a pure-Rust filter row over the decoded body | engine + UI | 0.4.2 |
| Batch import of files, folders, or URLs | Yaak (#706) | one pick, one report, one save | engine: import | 0.3.4 |
| Export a folder or a selection | Insomnia (#10689) | a tree picker over the export path, rather than collection-or-everything | UI over existing export | 0.4.3 |
| Theme packs | Bruno (#7815, #8153, #8877) | the `U66` pack, one JSONC per palette | UI | 0.4.0 |
| Create a workspace from the UI | Bruno | a new folder writes `restbook.json` plus a first collection, so a Git repo starts from the app rather than by hand; the window can open a workspace but not make one yet | UI over `FolderStore` | unassigned |
| `.bru` request import | Bruno | parse the `.bru` text shape for one file *and* a folder of them, plus Bruno's bundled `opencollection: 1.0.0` YAML, and a collection directory behind its `bruno.json`/`opencollection.yml` marker (shipped in `0.3.4`) | engine: import | `0.3.4` |
| Insomnia workspace import | Insomnia | parse an Insomnia export (v4 `_type`/`resources` and v5 `type: collection.insomnia.rest/5.0`) into collections and environments (shipped in `0.3.4`) | engine: import (+ `ImportFormat` variant) | `0.3.4` |
| Postman environment import | Postman | a standalone environment export (`_postman_variable_scope`, `values`) becomes an environment; the collection importer reads only the collection's own `variable` list (shipped in `0.3.4`) | engine: import (+ `ImportFormat` variant) | `0.3.4` |
| OpenAPI auth, folders, server variables | Yaak | map `security`/`securitySchemes` to the Auth tab instead of leaking a key as a header, group operations by `tags` into folders, and emit one environment per `servers` entry rather than using only the first URL | engine: import | unassigned |
| Review and commit in-app | Yaak, Zaku (`crates/git`) | git status for a workspace plus a commit of the changed request files | engine + UI | deferred; `1.0.0` at most |
| Import dialog | all three | file picker over `ImportFormat::detect`, with `BulkImport.skipped` reported | UI over existing engine | 0.1.7 |
| Recent workspaces | Zaku (`recent_projects`) | a list and switcher for `restbook.json` folders | UI + small persistence | 0.1.10 |
| CLI and agent access | Yaak | `send` / `import` / `export` on `crates/devcli` | engine (exists) | 0.3.x |
| Scale proof | Yaak (3,286-request claim) | a generated 3k-request workspace test that asserts the tree stays responsive | test only | 0.1.10 |
| Versioned migrations | Zaku (`sql`, `migrator`) | formalize the schema version + migration list before the collection work touches the database | engine | with 0.2.0 |
| Keyboard completeness | none of them advertise it | a `?` sheet built from the derived binding table, plus a palette audit test | UI | 0.1.10 |
| Crash dumps and symbol upload | Zaku | **not doing** — conflicts with "no telemetry" | — | — |
| Plugin runtime | Yaak, Bruno | **not doing** — out of scope | — | — |

restbook's HAR import and export are a lead, not a gap: neither Yaak nor Bruno
reads a HAR log. The importers here stay pure Rust per format rather than Yaak's
JS plugins, which is the same trade `00-scope.md` already makes against a plugin
runtime.
