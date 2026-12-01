# restbook — QoL backlog

What the app is missing once the core flows work. This is a working list, not a
plan of record: `02-ui-plan.md` owns milestones, `07-flows.md` owns "where does
this click land", and this file owns "what still feels unfinished".

Every item names the code that makes it true, so an item that gets fixed can be
checked off without re-deriving it. Items are ordered by user pain, not by size.

**Status:** the items still open are **3.6** (a tab does not reveal its row, in `0.2.7`), **3.13** (per-tab view state is never pruned, recorded open on purpose), **6.3** (the `restbook-ui` crate split, deliberate) and **6.6** (two type scales that disagree, in `0.1.11`). Open work, including those, is tracked in [`01-milestones.md`](01-milestones.md). The per-item text below is the record of what was wrong and what fixed it.

Priority:

| Priority | Meaning |
|---|---|
| **P1** | Loses data, or breaks an expectation a user forms in the first ten minutes |
| **P2** | Expected daily-use polish; the absence is noticed every session |
| **P3** | Nice to have; does not block work |

## Closed

| Item | Where |
|---|---|
| 1.1 Closing an unsaved draft asks first | `Workspace::confirm_close_tab`, `PendingDelete::Tab` |
| 1.2 Close X on every closable tab; dot is separate | `RequestPanel::render_tab_strip` |
| 1.3 Leaving-tab draft flush; every draft flushed on quit | `Workspace::select_tab`, `Workspace::flush_draft` |
| 1.4 Close / Close Others / Close to Right / Close All | `TabAction`, `PendingDelete::Tabs` |
| 1.5 Right-click menu on request tabs | `RequestPanel::tab_menu` (`ContextMenuExt`) |
| 1.6 Reopen Closed Tab | `Workspace::reopen_closed_tab`, `ReopenClosedTab` |
| 1.7 Duplicate Tab | `Tab::copy_of` |
| 1.8 Move tab left/right | tab context menu |
| 1.9 Middle-click close; double-click blank strip | `on_aux_click`, `on_double_click` |
| 1.10 Next/Previous tab bindings | `NextTab`, `PreviousTab`, `Workspace::select_relative` |
| 1.11 Tab tooltip with method + URL | `RequestPanel::render_tab_strip` |
| 1.12 Overflow tab list | `RequestPanel::render_tab_strip` |
| 1.13 A duplicated tab inherits its source's history origin | `Tab::copy_of`, `Workspace::duplicate_tab` → `adopt_active` |
| 2.1 Separate modified vs would-lose-content | `is_unsaved`, `close_needs_confirmation` |
| 2.2 Quit warns about dirty saved-origin tabs, with a remembered choice | `Workspace::close_window`, `Workspace::finish_quit` |
| 2.3 Save As for a bound tab | `Workspace::save_active_as`, `SaveRequestAs` |
| 2.4 Stable tab identity | `workspace/tabs.rs` (`TabId`, `TabEntry: PartialEq`) |
| 2.5 One owner for tab state | `workspace/tabs.rs` (`TabState`) |
| 3.1 View menu | titlebar window menu, `Workspace::panel_visible` |
| 3.2 Reset Layout command | `Command::ResetLayout`, `Workspace::reset_layout` |
| 3.3 Panel focus/close in the palette | `Command::FocusPanel` / `Command::ClosePanel` |
| 3.4 Panel dropdown menus | each pane's `Panel::dropdown_menu` |
| 3.5 Center layout decision recorded | `07-flows.md` "Default window layout" |
| 3.7 The Collections tree draws every row every frame | `CollectionsPanel::flatten`, `uniform_list("collections-rows")` |
| 3.8 A large import shows nothing while it works | `Workspace::show_import_busy`, `ImportFormat::detect` (B30) |
| 3.9 The destination picker built a menu row per collection and folder | `workspace/destination_picker.rs` (virtualized `Select`) |
| 4.1 Undo for a delete | `Workspace::undo_delete`, `FlashAction` |
| 4.2 Delete dialogs name the item | `Workspace::open_delete_dialog` |
| 4.3 Batch close confirmation copy | `close_tabs_copy`, `PendingDelete::Tabs` |
| 5.1 Palette matches shortcuts | `CommandItem::keywords` |
| 5.2 Settings keybinding | `OpenSettings`, `secondary-,` |
| 5.3 Close-window policy documented | `docs/12-keyboard-shortcuts.md` |
| 5.4 Collection verbs in the window menu | `CollectionsPanel::render_actions`, the `Command` table's menu slots |
| 6.1 Interactive preview | `src/preview.rs`, `--preview <pane>\|all` |
| 6.2 Deterministic element tree | `preview::tree` / `write_tree` |
| 6.4 Documented fast loop | `05-ui-guide.md` "The fast loop" |
| New tab opens a blank request | `Workspace::new_tab`, `Tab::blank` |
| Tab strip scrolls horizontally and selects the active tab into view | `RequestPanel::render_tab_strip`, `RequestPanel::set_tabs` |

## 1. Tabs

### 1.1 Closing an unsaved draft destroys it with no prompt — **P1**

Closed by design. A request is kept only once it is sent: typing or pasting fills
a tab in memory, so closing an unsent tab loses nothing that was ever persisted.
A tab whose Send minted a draft is recorded in History against `Draft{id}`;
closing it deletes the draft row, but that send still lists under *All* and can
be picked back. No prompt is needed because a kept request is recoverable and an
unkept one was never stored.

Refs: `Workspace::close_tab`, `Workspace::send` (`save_draft`).

### 1.2 The close button disappears on the tabs that most need it — **P1**

`render_tab_strip` draws the X only when `active && closable && !unsaved`; an
unsaved tab shows a dot instead. Inactive tabs have no close button at all. So
the only way to close a dirty tab is a keybinding, and it destroys the draft
(1.1).

**Fix:** show the X on hover on every closable tab and keep the dot as a
separate status glyph. The dot is the warning; it should not remove the
affordance.

Refs: `crates/app/src/panels/request.rs` (`render_tab_strip`), `02-ui-plan.md`
U14.

### 1.3 Draft persistence only covers the active tab — **P1**

Closed. A draft row exists only after Send mints it, and every write — the
debounce, a tab switch, and quit — is update-only: it updates the tab's existing
row and never inserts for a tab with no owner. `select_tab` flushes the leaving
tab, and quit flushes every draft tab.

Refs: `crates/app/src/workspace/persistence.rs` (`save_draft`, `persist_draft`,
`persist_tab_draft`), `Workspace::select_tab`, `Workspace::flush_draft`.

### 1.4 No Close Others / Close to Right / Close All — **P1**

The only bulk verb is closing one tab at a time. With one confirmation per dirty
tab this becomes a click storm.

**Fix:** one `TabAction` enum (`Close`, `CloseOthers`, `CloseToRight`,
`CloseAll`) routed from the request panel to the workspace. For a batch, use one
summary dialog ("3 tabs have unsaved changes") with **Discard all / Cancel**,
not one dialog per tab.

Refs: `RequestPanel::Event`, `Workspace::close_tab`; `07-flows.md` request-panel
table.

### 1.5 No right-click menu on request tabs — **P1**

Collections rows already have the exact capability (U52) via
`ContextMenuExt::context_menu`, with one builder serving both the ellipsis and
the right-click. Request tabs are custom cells (`h_flex().id(("request-tab",
index))`) with only `on_click`.

**Fix:** `.context_menu(...)` on the tab cell, calling the same builder and
emitting `Event::TabAction`. The id is already per-tab, so element state does not
collide.

Refs: `crates/app/src/panels/request.rs` (`render_tab_strip`),
`02-ui-plan.md` U52, `gpui_kit::component::menu::ContextMenuExt`.

### 1.6 No Reopen Closed Tab — **P2**

`close_tab` removes the tab and drops its content. There is no history of closed
tabs, so an accidental close is unrecoverable (worse when the draft was already
deleted).

**Fix:** keep a small `Vec<Tab>` stack in `Workspace`, push on close (including
draft payload), clear on launch, and add a command + binding.

Refs: `Workspace::close_tab`.

### 1.7 No Duplicate Tab — **P2**

The workaround is New Tab + re-open from the sidebar, which loses the live
edits. `Tab::copy_of` existed and was removed when New Tab became blank; a
Duplicate verb is where that behavior belongs.

**Fix:** re-add `Tab::copy_of` behind `TabAction::Duplicate`, assigning a new
draft row (do not share the source's `draft` id).

Refs: `Workspace::new_tab` (history of `Tab::copy_of`).

### 1.8 No drag reorder / move a tab — **P2**

Tabs are a fixed-order `Vec`. Dock panels already drag and reorder through
`DockArea`; request tabs do not.

**Fix:** either an up/down pair in the context menu first (cheap), then
`on_drag`/`drag_over` between tab cells; update `active_tab` when moving.

Refs: `RequestPanel::render_tab_strip`, `Workspace::tabs`.

### 1.9 No middle-click close or double-click empty strip — **P2**

Both are standard browser/editor gestures, and both are one listener on an
element that already has an id.

**Fix:** `on_aux_click` (middle) = close; `on_double_click` on the strip's empty
area = new tab.

Refs: `RequestPanel::render_tab_strip`.

### 1.10 No next/previous tab bindings — **P2**

Tabs can only be selected by clicking. The palette binds `Ctrl+N`/`Ctrl+P` for
its own list, but the app has no `Ctrl+Tab`, `Ctrl+Shift+Tab`, or
`Ctrl+PageUp/Down`.

**Fix:** add `NextTab` / `PreviousTab` actions in `actions::bindings()`, handled
by the workspace with wrap-around.

Refs: `crates/app/src/actions.rs`, `Workspace::select_tab`.

### 1.11 Truncated tab labels have no tooltip — **P2**

A tab label is the URL without its scheme, capped at 220px and truncated. The
tab carries no tooltip with the full address.

**Fix:** `.tooltip(...)` on the tab cell with method + URL, so a truncated label
still names the request it stands for.

Refs: `RequestPanel::render_tab_strip`.

### 1.12 No overflow menu / tab list — **P3**

The strip now scrolls, but there is no "all open tabs" dropdown for a keyboard
or mouse user who does not want to hunt sideways.

**Fix:** a menu button at the strip's right edge listing `TabEntry`s, reusing the
same select event.

Refs: `RequestPanel::render_tab_strip`.

### 1.13 A duplicated tab inherits its source's history origin — **P3**

Closed. `Tab::copy_of` clears `node` and `draft`, so the copy's own `origin()`
is `Standalone`, and `duplicate_tab` adopts it through `adopt_active`, which
writes `document.origin = tab.origin()` before any send can read the document.
The source's origin is still copied into the new document and immediately
overwritten; only that redundant read remains.

Refs: `crates/app/src/workspace/tabs.rs` (`Tab::copy_of`, `duplicate_tab`,
`adopt_active`).

## 2. Dirty / unsaved semantics

### 2.1 "Edited since save" and "would lose content" are conflated — **P1**

`is_unsaved` is `saved.is_some_and(|baseline| baseline != current)`, so a
never-saved draft with a filled URL is *not* marked unsaved, yet closing it
deletes its draft row. Two different questions share one flag.

**Fix:** define both explicitly:

- `is_modified` — has a saved baseline and differs (drives the dot).
- `would_lose_content` — non-blank request, or an existing draft (drives the
  close confirmation).

Refs: `crates/app/src/panels/request.rs` (`is_unsaved`),
`crates/app/src/workspace/mod.rs` (`Tab.saved`, `Tab.draft`).

### 2.3 No "Save As" for a bound tab — **P2**

A bound tab's Save always updates in place (`commit_save(node, ...)`); there is
no way to fork it into another collection. The dialog only appears for unbound
tabs, where the button is labelled "Save As".

**Fix:** add `SaveAs` as a separate action/menu item that opens the save dialog
with the current name prefilled and `node = None`, so it creates a new entry.

Refs: `Workspace::save_active`, `Workspace::open_save_dialog`,
`RequestPanel::render_url_row` (`save_label`).

### 2.4 Tab identity is an index, and `set_tabs` compares selected fields — **P2**

Reordering, closing, and the async draft write all use `usize`. `set_tabs`
early-returns when `label`, `method`, and `saved` match, so a new field added to
`TabEntry` will silently not repaint.

**Fix:** introduce a `TabId`, use it in events (`SelectTab(TabId)`,
`CloseTab(TabId)`), and derive `PartialEq` on `TabEntry` so comparison cannot
drift.

Refs: `crates/app/src/panels/request.rs` (`TabEntry`, `set_tabs`),
`crates/app/src/workspace/mod.rs` (`Tab`).

### 2.5 `Tab` (workspace) and `TabEntry` (panel) mirror each other — **P2**

Every tab field is maintained in two structs by hand. This is where the "big"
feeling of tab management comes from, not from the dock.

**Fix:** move both into a `tabs.rs` with one `TabState` and one borrowed
`TabEntry` projection. No new abstraction, just one owner.

Refs: `crates/app/src/workspace/mod.rs`, `crates/app/src/panels/request.rs`.

## 3. Panels and layout

The dock already handles drag, split, close, zoom, collapse, resize, and
`dump()`/`load()`. These items are app-level policy only.

### 3.1 No View menu — **P2**

The titlebar menu has Command palette, History, Copy log path, Copy recent log,
and Settings. Collections and Environment are palette-only.

**Fix:** add a "View" section listing every `PanelName` with a checkmark for the
visible ones; reuse `reveal_panel` / `focus_panel`.

Refs: `Workspace::render` (titlebar dropdown), `Workspace::reveal_panel`.

### 3.2 No Reset Layout command — **P2**

A broken arrangement can only be fixed by deleting `layout.json` and
restarting. `install_layout` already knows the default.

**Fix:** add `ResetLayout` to the palette: call `apply_layout` with the first-run
lists, then persist.

Refs: `Workspace::install_layout`, `Workspace::apply_layout`,
`workspace/persistence.rs`.

### 3.3 Panel close/focus is not in the palette — **P3**

`Command` covers toggling Collections and Environment and focusing History, but
not "close this panel" or "focus the next pane".

**Fix:** add `FocusPanel(PanelName)` and `ClosePanel(PanelName)` commands; the
dock APIs already exist (`remove_panel`, `focus_panel`).

Refs: `panels/command_palette.rs` (`Command`), `Workspace::run_command`.

### 3.4 `Panel::dropdown_menu` is unused — **P3**

The kit gives every dock panel a ▾ menu; none of the five panes adds anything to
it, so the menu is the generic dock menu only.

**Fix:** let a pane contribute its own items (for Request: Save As, Duplicate,
Paste cURL), which also gives dock panels a natural home for panel actions.

Refs: `gpui_component::dock::Panel::dropdown_menu`, the five pane `Panel` impls.

### 3.6 Switching tabs does not reveal the request in Collections — **P2**

A row click moves the Collections selection and opens the tab, but the reverse
never happens: selecting a tab bound to a saved request leaves the sidebar
selection where it was, and does not scroll the tree to that node. The pane has
no way to be told — only pane → workspace events exist, never the other way.

**Fix:** add a `CollectionsPanel::reveal_node(node)` that resolves the node to
its collection and folder path (`owner_collection`, `find_in_items_all`), sets
`selection`, expands every ancestor in `collapsed`, and notifies; call it from
`adopt_active` when `tab.origin()` is `Saved { node }`. Scrolling the row into
view needs the scroll offset the virtual list brought in 3.7, so it lands on
top of that item.

Refs: `Workspace::adopt_active` (`workspace/tabs.rs`), `panels/collections/mod.rs`
(`Selection`, `prune_selection`), `07-flows.md` "Collections: request row click".

### 3.10 The request editor tables draw every row every frame — **P3**

`panels/editor/kv_table.rs` (headers, query params) and
`panels/editor/parts_table.rs` (form-data, multipart) build one widget — a
checkbox, two inputs, and an action strip — per row in a plain `v_flex` loop,
inside `editor-tab-body`'s `overflow_y_scrollbar`. Nothing virtualizes them, so a
request with hundreds of params or multipart parts re-lays out every row on each
keystroke that notifies the editor. It is the same shape the Collections tree had
before 3.7, scoped to a single request, and only bites a request built by hand or
one with a very large form body — an OpenAPI import produces handfuls, so it is
not the 0.2.2 case.

**Fix:** flatten each table to a row list and paint it with `uniform_list` as the
tree does (`Rows`/`PartRows` already own the row entities, so the list captures
them by `Rc`). The rows are fixed-height, so no variable-height model is needed.
Its natural home is the `0.5.0` request panel redesign, which rewrites this
editor's layout anyway; until then it is an unassigned P3.

Refs: `panels/editor/kv_table.rs` (`render`), `panels/editor/parts_table.rs`
(`render`), `panels/request.rs` (`render_editor`, `editor-tab-body`), 3.7.

### 3.11 The window does not remember its size or position — **P3**

Every launch opens at the same 1280×820 at a fixed origin. The layout policy
already fits the docks to whatever width the window has (`sync_dock_fit`), so a
restored size only improves the first frame; it is not a prerequisite for the
region minimums.

**Fix:** persist the last `WindowBounds` (size and origin, clamped to a display
from `cx.displays()`) beside `layout.json` and pass it as `window_bounds`, with
the saved `MIN_WINDOW_WIDTH`/`MIN_WINDOW_HEIGHT` still enforced. A monitor that
has gone away falls back to the default bounds.

Refs: `main.rs` (`WindowOptions.window_bounds`), `workspace/persistence.rs`.

### 3.12 The URL's query string is not shown in the Params tab — **P2**

`RequestDef.url` may carry `?key=value` and `RequestDef.params` is a second,
separate list. `prepare()` keeps the URL's query and appends the enabled param
rows after it, so a pasted address with `?mpeNumber=…` sends correctly but the
Params tab reads "No rows yet", and the two are never reconciled — a param row
with the same key as the URL sends that key twice. Postman parses the URL query
into the Params table and strips it from the URL, which is why the empty table
looks wrong here.

**Fix:** pick one of two policies:

- **Copy only** — keep the two sources, but the Params empty state names the URL
  query ("The query string in the URL is sent as-is") while the URL contains a
  `?`.
- **Sync** — on paste or blur, parse the URL query into `params` rows and strip
  it from the URL, the way `import/bruno.rs` merges them. Only on a committed
  edit, never per keystroke, and only when it round-trips losslessly.

Refs: `core/src/prepare.rs` (`prepare_with` query folding),
`panels/editor/kv_table.rs`, `panels/editor/mod.rs` (Params tab),
`core/src/import/bruno.rs` (`query_rows`).

### 3.13 Per-tab view state is never pruned — **P3**

`RequestPanel.view_tabs` and `ResponsePanel.view` are keyed by the document's
`EntityId` and are never removed when a tab closes, so the maps grow with every
tab opened in a session. Bounded by the number of tabs opened, never read for a
closed tab, so it costs memory rather than correctness.

**Fix:** drop the entry in each pane's `set_document` when the leaving document
is no longer in `Workspace::documents`, or prune on `close_tab`.

Refs: `crates/app/src/panels/request.rs` (`view_tabs`),
`crates/app/src/panels/response.rs` (`view`).

## 4. Dialogs and destructive actions

Prompts are app-only by construction: `crates/core`, `crates/transport`, and
`crates/store` have no GPUI dependency, so the engine cannot ask a question and
never tries to. Core validates and performs a delete; the workspace decides
whether to ask first and how to phrase it. Every item below is therefore a
`crates/app` change, and adding a dialog must not push policy into the engine.

### 4.1 No undo / soft delete — **P2**

Deleting a collection, folder, request, environment, or draft is permanent.
Delete has a confirmation (unlike close), but no recovery.

**Fix:** either a short-lived undo toast ("Collection deleted · Undo") backed by
the deleted value, or a trash marker in the store. The toast path is cheaper and
matches the existing flash.

Refs: `Workspace::perform_delete`, `chrome::flash`.

### 4.2 Delete confirmations are generic — **P3**

"Delete this item? This cannot be undone." does not name the item or show its
path. The dialog can already name environments; items and collections could too.

**Fix:** pass the row's display name and, for items, `collection / folder` path
into `open_delete_dialog`.

Refs: `Workspace::open_delete_dialog`, `collections_panel::RowTarget`.

### 4.3 No batch confirmation copy — **P2**

Once Close Others exists (1.4), the dialog needs a clear summary and a danger
action that does not read like it saves. This is a copy/design decision to make
with 1.4, not separately.

Refs: `open_delete_dialog` (tone to match).

## 5. Keyboard and command palette

### 5.1 The palette matches labels only — **P3**

Typing `ctrl+shift+v` finds nothing; search is over the title text. The shortcut
is already computed for display.

**Fix:** index the formatted shortcut alongside the label and match both.

Refs: `panels/command_palette.rs` (`rows`, `Row::action`).

### 5.2 Settings has no keybinding — **P3**

It is palette-only and titlebar-menu-only. Every other app-level surface has a
shortcut.

**Fix:** bind `secondary-,` (the conventional preferences shortcut) to an
`OpenSettings` action.

Refs: `actions::bindings()`, `Workspace::open_settings`.

### 5.3 No close-window / close-all-windows shortcut owned by the app — **P3**

`secondary-w` closes a request tab, not the window; the platform owns the
window. Fine, but worth stating in `07-flows.md` so it is not mistaken for a
missing binding.

Refs: `actions::bindings()`.

## 6. Developer experience

### 6.1 No interactive preview / storybook — **P2**

`TestAppContext` render tests are headless and record pixels but cannot compare
or display them. Seeing a pane requires the whole window, dock, store, and
updater.

**Fix:** add `--preview <pane>` and `--preview all` to `main.rs` (plain
`env::args`), root view = one pane with a fixture `Document` and `MemoryStore`,
reusing the `open_owned` wiring from `response.rs`'s render tests.

Refs: `crates/app/src/main.rs`, `panels/response.rs` (`mod render_tests`).

### 6.2 No fixture/screenshot path — **P2**

Render tests exercise every response shape, but there is no way to dump the
element tree or a deterministic screenshot for a visual diff.

**Partly done.** `preview::tree` writes a deterministic bounds tree, and
`response.rs` is the one pane that dumps it (`target/preview/response-numbered.txt`).
Two gaps remain:

1. **No pane dumps a tree but the response pane**, so a change to the
   Collections header or the Settings rows has no artifact at all. Extending
   the dump is following an existing pattern: add `debug_selector`s, a
   `TREE_SELECTORS` list, and one `write_tree` call.
2. **No pixels.** The tree proves where a box landed, not whether it reads
   well. GPUI has no headless renderer on Windows, so a real screenshot needs
   Linux (Xvfb + Mesa lavapipe) or macOS (Metal). WSL Debian is a viable host
   for the Linux half; nothing verifies that `--preview` renders under lavapipe
   yet, so that is a spike, not a known-good setup.

**Fix:** (1) first, for every pane that has a `render_tests` module; (2) only if
pixel review is actually wanted, as a separate spike that either produces a
capture or records why it cannot.

Refs: `panels/response.rs` (`render_tests`), `src/preview.rs` (`tree`),
`02-ui-plan.md` U45.

### 6.3 App crate holds everything, so preview needs the full dependency graph — **P3**

**Still open, deliberate.** The preview build links the full app (updater,
reqwest blocking, optionally SQLCipher); use `--no-default-features` to drop
SQLCipher until the `restbook-ui` split is worth doing.

`crates/app` is already excluded from the engine workspace (good), but the
binary still links updater, reqwest blocking, and optionally SQLCipher. A preview
build pays for all of it.

**Fix:** split `restbook-ui` (panes, document, theme, variables) from the thin
`main`; the preview binary can then build without updater. Use
`--no-default-features` in the meantime to drop SQLCipher.

Refs: `crates/app/Cargo.toml`, `scripts/dev.sh`.

### 6.4 No documented "fast loop" — **P3**

The guide says how to run and test, but not that `cargo check` (about 7 s after
deps) is the inner loop and `cargo run --no-default-features` is the fast visual
one.

**Fix:** one short section in `05-ui-guide.md`.

Refs: `docs/05-ui-guide.md` ("Run and verify"), `scripts/dev.sh`.

### 6.6 Two type scales: rem helpers and `Metrics` px disagree — **P2**

**Still open.** The panes render their text two ways, and the two do not give
the same sizes for the same role.

| Spelling | Resolves to | Uses |
|---|---|---|
| `.text_sm()` / `.text_xs()` | 14px / 12px (0.875 and 0.75 rem) | 19 files, ~55 sites |
| `.text_size(px(metrics.font_body))` and friends | 13 / 12 / 11 / 10.5 px | 5 files, 17 sites |

So `.text_xs()` and `font_small` happen to match at 12px, but `.text_sm()` is
14px where `font_body` is 13px, and `font_xs` (11px) has no rem equivalent at
all. A label styled one way next to a label styled the other is a visible
1–2px mismatch with no rule behind it, which is what makes the panes read as
"unwell" rather than as a deliberate density.

The split is not arbitrary: `09-gpui-kit-audit.md` §1.2/§1.3 deleted the raw
`px()` literals in favour of `Metrics`, and the design guide says application
layout should use rem helpers and not `px()` at all. Both changes were right on
their own; neither reconciled them with the other.

**Fix:** pick one scale and delete the other.

1. **Rem helpers, `Metrics` keeps spacing only.** Drop `font_body`, `font_small`,
   `font_xs`, and `font_badge` from `Metrics` and use `text_sm`/`text_xs`/`text_2xs`.
   Matches the design guide and the zoom axis. `font_badge` has no rem slot, so
   it either becomes `text_2xs` or stays as the one audited exception.
2. **`Metrics` everywhere.** Replace the 55 rem sites with `metrics.*` tokens.
   Keeps 13px as the body size, which is denser and is what the panes were
   tuned against, but contradicts the guide and needs an audit row.

(1) is the smaller diff and the one the guide asks for; (2) is the one that
preserves today's look. Decide by taking a capture of each pane before choosing,
since the difference is 1–2px and reads as density, not as a scale.

**Do not** fix this one file at a time: half-converted files are worse than
either end state, and the mismatch is only visible when two roles sit side by
side.

Refs: `crates/app/src/theme.rs` (`Metrics`), `09-gpui-kit-audit.md` §1.2–1.3,
`gpui-kit-design-guides` ("Zoom, base font, and `rem`").

### 6.7 Snapshot omits response headers — **P2**

The snapshot image carries the request as a cURL command and the response body as
it reads, so nothing shows what the server sent back besides the body itself. The
web reference this feature follows includes the headers. Deferred from the first
cut to keep the image to two blocks; draw them under the status line in the next
minor release and delete this entry.

## 7. What Zed has that we deliberately do not

This is here so the absences above do not turn into a refactor.

| Zed feature | Why we skip it |
|---|---|
| Generic `Item` trait + `ItemHandle` | We have one tabbable type (a request). An enum plus `TabId` is cheaper and type-checked. Revisit at 3+ item types. |
| `ItemRegistry` / `SerializableItem` | `PanelName` plus "persist names only" already restores layouts. A registry would rebuild live entities, which is the thing `workspace/persistence.rs` exists to avoid. |
| Full pane toolbars | `Panel::dropdown_menu` (3.4) covers the app-level actions without a new toolbar per pane. |

Refs: `02-ui-plan.md` "Where GPUI is not like Zed".
